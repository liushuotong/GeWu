#![cfg(target_os = "linux")]

use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use tokio::process::Command;

async fn service(root: &Path) -> Arc<WorkflowService> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(4)
        .connect(&format!(
            "sqlite://{}?mode=rwc",
            root.join("runs.db").display()
        ))
        .await
        .unwrap();
    let host = WorkflowHost::new(
        pool.clone(),
        ModelCatalog {
            entries: Arc::new(BTreeMap::new()),
            default: "unused".into(),
        },
        vec![],
        Arc::new(BTreeMap::new()),
        Default::default(),
    );
    WorkflowService::new(pool, root.join("work"), Arc::new(host))
        .await
        .unwrap()
}

fn spawn(root: &Path, resume: bool) -> tokio::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "recovery_worker", "--nocapture"])
        .env("GEWU_WORKFLOW_RECOVERY_ROOT", root)
        .env(
            "GEWU_WORKFLOW_RECOVERY_RESUME",
            if resume { "1" } else { "0" },
        )
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

fn spawn_loop(root: &Path, resume: bool) -> tokio::process::Child {
    Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "loop_recovery_worker",
            "--nocapture",
        ])
        .env("GEWU_WORKFLOW_RECOVERY_ROOT", root)
        .env(
            "GEWU_WORKFLOW_RECOVERY_RESUME",
            if resume { "1" } else { "0" },
        )
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(90), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sigkill_resume_reuses_accepted_producer_and_cleans_the_interrupted_script() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("produce.py"),"import os,json\nfrom pathlib import Path\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\nwith open(r/'produce-count','a') as f: f.write('called\\n')\nPath('report.md').write_text('frozen evidence')\nprint('{}')").unwrap();
    std::fs::write(root.path().join("wait.py"),"import os,json,sys,time\nfrom pathlib import Path\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\nx=json.load(sys.stdin)\nassert Path(x['inputs']['report']['path']).read_text()=='frozen evidence'\nwith open(r/'wait-count','a') as f: f.write(str(os.getpid())+'\\n')\nwhile not (r/'release').exists(): time.sleep(0.02)\nprint(json.dumps({'passed':False}))").unwrap();
    let source = r#"schema_version: 1
name: recovery
nodes:
 - id: producer
   uses: "@evaluation"
   with: {interpreter: python3, script: produce.py}
   outputs: {report: {type: file, path: report.md, min_bytes: 1}}
 - id: waiting
   uses: "@evaluation"
   with: {interpreter: python3, script: wait.py}
   policy: {max_attempts: 2}
   inputs: {report: {from: producer.report}}
   outputs: {score: {type: json}}
"#;
    std::fs::write(root.path().join("workflow.yaml"), source).unwrap();
    let mut child = spawn(root.path(), false);
    until(|| {
        std::fs::read_to_string(root.path().join("wait-count"))
            .is_ok_and(|v| v.lines().count() == 1)
    })
    .await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    std::fs::write(
        root.path().join("produce.py"),
        "raise Exception('must not reload')",
    )
    .unwrap();
    std::fs::write(
        root.path().join("wait.py"),
        "raise Exception('must use frozen script')",
    )
    .unwrap();
    std::fs::write(root.path().join("workflow.yaml"), "invalid: mutated").unwrap();
    let mut resumed = spawn(root.path(), true);
    until(|| {
        std::fs::read_to_string(root.path().join("wait-count"))
            .is_ok_and(|v| v.lines().count() == 2)
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(root.path().join("produce-count"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let pids = std::fs::read_to_string(root.path().join("wait-count")).unwrap();
    let original = pids.lines().next().unwrap();
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{original}/stat")) {
        assert!(
            stat.rsplit_once(')')
                .unwrap()
                .1
                .trim_start()
                .starts_with('Z'),
            "Original script still alive"
        );
    }
    std::fs::write(root.path().join("release"), "ready").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(15), resumed.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let service = service(root.path()).await;
    let view = service.get("workspace", "recover-run").await.unwrap();
    assert_eq!(view.status, "succeeded");
    assert_eq!(view.outputs["waiting"]["score"]["passed"], false);
    assert_eq!(
        view.nodes.as_array().unwrap()[1]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn sigkill_resume_inside_round_two_reuses_research_and_prior_review_state() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("research.py"),
        "import json,os\nfrom pathlib import Path\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\np=r/'research-count'\np.write_text((p.read_text() if p.exists() else '')+'x')\nprint(json.dumps({'notes':'frozen'}))",
    )
    .unwrap();
    std::fs::write(
        root.path().join("report.py"),
        "import json,os,sys\nfrom pathlib import Path\nx=json.load(sys.stdin)\nloop=x['inputs']['_loop']\nif loop['round']>1:\n assert loop['previous_review']['feedback']=='Add one source'\n assert Path(loop['previous_candidate']['path']).read_text()=='draft 1'\nPath('report.md').write_text('draft '+str(loop['round']))\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\np=r/'report-count'\np.write_text((p.read_text() if p.exists() else '')+'x')\nprint('{}')",
    )
    .unwrap();
    std::fs::write(
        root.path().join("review.py"),
        "import json,os,sys,time\nfrom pathlib import Path\nx=json.load(sys.stdin)\ncandidate=Path(x['inputs']['candidate']['path']).read_text()\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\np=r/'review-count'\ncount=int(p.read_text().splitlines()[-1])+1 if p.exists() else 1\nwith p.open('a') as f: f.write(str(count)+'\\n')\nif candidate=='draft 1':\n review={'decision':'revise','feedback':'Add one source','issues':[{'id':'source','blocking':True,'message':'Cite a source'}]}\nelse:\n (r/'round-two-started').write_text(str(os.getpid()))\n while not (r/'release').exists(): time.sleep(0.02)\n review={'decision':'accept','feedback':'Complete','issues':[]}\nprint(json.dumps({'review':review}))",
    )
    .unwrap();
    let source = r#"schema_version: 2
name: recovery-loop
entry: research
timeout_ms: 60000
max_steps: 64
nodes:
 - id: research
   uses: "@evaluation"
   with: {interpreter: python3, script: research.py}
   outputs: {notes: {type: json, pointer: /notes}}
 - id: report
   uses: "@evaluation"
   with: {interpreter: python3, script: report.py}
   inputs: {notes: {from: research.notes}}
   outputs: {candidate: {type: file, path: report.md}}
 - id: review
   uses: "@evaluation"
   with: {interpreter: python3, script: review.py}
   inputs: {candidate: {from: report.candidate}}
   outputs: {decision: {type: json, pointer: /review}}
   policy: {max_attempts: 3}
edges: [[research, report], [report, review]]
loops:
 - id: peer-review
   body: [report, review]
   max_rounds: 3
   candidate: {from: report.candidate}
   review: {from: review.decision}
"#;
    std::fs::write(root.path().join("workflow.yaml"), source).unwrap();

    let mut child = spawn_loop(root.path(), false);
    until(|| root.path().join("round-two-started").exists()).await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();

    let mut resumed = spawn_loop(root.path(), true);
    until(|| {
        std::fs::read_to_string(root.path().join("review-count"))
            .is_ok_and(|value| value.lines().count() >= 3)
    })
    .await;
    std::fs::write(root.path().join("release"), "continue").unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(30), resumed.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );

    assert_eq!(
        std::fs::read_to_string(root.path().join("research-count"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("report-count")).unwrap(),
        "xx"
    );
    let service = service(root.path()).await;
    let view = service.get("workspace", "loop-recover-run").await.unwrap();
    assert_eq!(view.status, "succeeded");
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect(&format!(
            "sqlite://{}?mode=ro",
            root.path().join("runs.db").display()
        ))
        .await
        .unwrap();
    let state: serde_json::Value =
        sqlx::query_scalar("SELECT checkpoint_json FROM gg_instances WHERE id=?")
            .bind("loop-recover-run")
            .fetch_one(&pool)
            .await
            .map(|checkpoint: String| serde_json::from_str(&checkpoint).unwrap())
            .unwrap();
    assert_eq!(state["state"]["loops"]["peer-review"]["status"], "accepted");
    assert_eq!(
        state["state"]["loops"]["peer-review"]["history"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
#[ignore = "Subprocess fixture invoked by SIGKILL recovery test"]
async fn recovery_worker() {
    let root = std::path::PathBuf::from(std::env::var_os("GEWU_WORKFLOW_RECOVERY_ROOT").unwrap());
    let service = service(&root).await;
    if std::env::var("GEWU_WORKFLOW_RECOVERY_RESUME").unwrap() == "1" {
        service.resume("workspace", "recover-run").await.unwrap();
    } else {
        service
            .submit(
                "workspace",
                &root,
                "recover-run",
                &std::fs::read_to_string(root.join("workflow.yaml")).unwrap(),
            )
            .await
            .unwrap();
    }
    let view = service.wait("workspace", "recover-run").await.unwrap();
    assert_eq!(view.status, "succeeded", "{:?}", view.error);
}

#[tokio::test]
#[ignore = "Subprocess fixture invoked by loop SIGKILL recovery test"]
async fn loop_recovery_worker() {
    let root = std::path::PathBuf::from(std::env::var_os("GEWU_WORKFLOW_RECOVERY_ROOT").unwrap());
    let service = service(&root).await;
    if std::env::var("GEWU_WORKFLOW_RECOVERY_RESUME").unwrap() == "1" {
        service
            .resume("workspace", "loop-recover-run")
            .await
            .unwrap();
    } else {
        service
            .submit(
                "workspace",
                &root,
                "loop-recover-run",
                &std::fs::read_to_string(root.join("workflow.yaml")).unwrap(),
            )
            .await
            .unwrap();
    }
    let view = service.wait("workspace", "loop-recover-run").await.unwrap();
    assert_eq!(view.status, "succeeded", "{:?}", view.error);
}

#[tokio::test]
async fn cancel_after_host_crash_still_drains_owned_script_resources() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("wait.py"),"import os,time\nfrom pathlib import Path\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\n(r/'wait-count').write_text(str(os.getpid()))\ntime.sleep(60)\nprint('{}')").unwrap();
    std::fs::write(root.path().join("workflow.yaml"),"schema_version: 1\nname: cancel\nnodes:\n - id: wait\n   uses: \"@evaluation\"\n   with: {interpreter: python3, script: wait.py}\n   policy: {max_attempts: 2}\n").unwrap();
    let mut child = spawn(root.path(), false);
    until(|| {
        std::fs::read_to_string(root.path().join("wait-count"))
            .is_ok_and(|v| v.parse::<u32>().is_ok())
    })
    .await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    let service = service(root.path()).await;
    service.cancel("workspace", "recover-run").await.unwrap();
    let view = service.wait("workspace", "recover-run").await.unwrap();
    // GraphStore uses failed for canceled work; the durable intent is separate.
    assert_eq!(view.status, "failed", "{:?}", view.error);
    assert!(view.cancel_requested);
    let pid = std::fs::read_to_string(root.path().join("wait-count")).unwrap();
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        assert!(
            stat.rsplit_once(')')
                .unwrap()
                .1
                .trim_start()
                .starts_with('Z'),
            "Canceled script is still alive"
        );
    }
}

#[tokio::test]
async fn resume_integrity_errors_are_visible_in_the_durable_run_view() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("produce.py"),
        "open('report.md','w').write('accepted')\nprint('{}')",
    )
    .unwrap();
    std::fs::write(root.path().join("wait.py"),"import os,time\nfrom pathlib import Path\nr=Path(os.environ['GEWU_WORKFLOW_RECOVERY_ROOT'])\n(r/'wait-count').write_text(str(os.getpid()))\nwhile not (r/'release').exists(): time.sleep(0.02)\nprint('{}')").unwrap();
    std::fs::write(root.path().join("workflow.yaml"),"schema_version: 1\nname: integrity\nnodes:\n - id: producer\n   uses: \"@evaluation\"\n   with: {interpreter: python3, script: produce.py}\n   outputs: {report: {type: file, path: report.md}}\n - id: wait\n   uses: \"@evaluation\"\n   with: {interpreter: python3, script: wait.py}\n   policy: {max_attempts: 2}\n").unwrap();
    let mut child = spawn(root.path(), false);
    until(|| root.path().join("wait-count").exists()).await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    fn corrupt(root: &Path) -> bool {
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() && corrupt(&path) {
                return true;
            }
            if path.file_name().unwrap() == "report.md"
                && path.parent().unwrap().file_name().unwrap() == "artifacts"
            {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
                std::fs::write(path, "corrupted").unwrap();
                return true;
            }
        }
        false
    }
    assert!(corrupt(&root.path().join("work")));
    let service = service(root.path()).await;
    service.resume("workspace", "recover-run").await.unwrap();
    let view = service.wait("workspace", "recover-run").await.unwrap();
    std::fs::write(root.path().join("release"), "stop original script").unwrap();
    assert!(!view.running);
    assert!(
        view.error
            .as_deref()
            .is_some_and(|e| e.contains("corruption")),
        "Missing driver error: {view:?}"
    );
    let fresh = self::service(root.path()).await;
    assert!(
        fresh
            .get("workspace", "recover-run")
            .await
            .unwrap()
            .error
            .as_deref()
            .is_some_and(|e| e.contains("corruption"))
    );
}

#[tokio::test]
async fn cold_cancellation_does_not_require_the_missing_execution_interpreter() {
    let root = tempfile::tempdir().unwrap();
    let interpreter = root.path().join("runtime-sh");
    std::fs::copy("/bin/sh", &interpreter).unwrap();
    std::fs::write(root.path().join("wait.sh"),"printf '%s' \"$$\" >\"$GEWU_WORKFLOW_RECOVERY_ROOT/wait-count\"\nwhile [ ! -f \"$GEWU_WORKFLOW_RECOVERY_ROOT/release\" ]; do sleep 0.02; done\nprintf '{}\\n'\n").unwrap();
    let source = format!(
        "schema_version: 1\nname: missing-interpreter\nnodes:\n - id: wait\n   uses: \"@evaluation\"\n   with: {{interpreter: {}, script: wait.sh}}\n   policy: {{max_attempts: 2}}\n",
        serde_json::to_string(&interpreter).unwrap()
    );
    std::fs::write(root.path().join("workflow.yaml"), source).unwrap();
    let mut child = spawn(root.path(), false);
    until(|| {
        std::fs::read_to_string(root.path().join("wait-count"))
            .is_ok_and(|v| v.parse::<u32>().is_ok())
    })
    .await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    std::fs::remove_file(interpreter).unwrap();
    let service = service(root.path()).await;
    assert!(service.resume("workspace", "recover-run").await.is_err());
    let canceled = service.cancel("workspace", "recover-run").await;
    if canceled.is_err() {
        std::fs::write(root.path().join("release"), "unblock failed test").unwrap();
    }
    assert!(
        canceled.is_ok(),
        "Cleanup should not require executable resources: {canceled:?}"
    );
    let view = service.wait("workspace", "recover-run").await.unwrap();
    assert!(!view.running && view.cancel_requested);
    assert_eq!(view.status, "failed");
    let pid = std::fs::read_to_string(root.path().join("wait-count")).unwrap();
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        assert!(
            stat.rsplit_once(')')
                .unwrap()
                .1
                .trim_start()
                .starts_with('Z'),
            "Owned script still running"
        );
    }
}
