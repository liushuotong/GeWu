use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, sync::Arc};

async fn service(root: &Path) -> (Arc<WorkflowService>, sqlx::SqlitePool) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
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
    (
        WorkflowService::new(pool.clone(), root.join("runs"), Arc::new(host))
            .await
            .unwrap(),
        pool,
    )
}

fn py_path(path: &Path) -> String {
    serde_json::to_string(path.to_str().unwrap()).unwrap()
}

fn write_fixture(root: &Path, reviewer: &str) -> String {
    let research_count = py_path(&root.join("research-count"));
    let publish_count = py_path(&root.join("publish-count"));
    std::fs::write(
        root.join("research.py"),
        format!(
            "from pathlib import Path\nimport json\np=Path({research_count})\np.write_text((p.read_text() if p.exists() else '')+'x')\nprint(json.dumps({{'notes':'frozen source evidence'}}))"
        ),
    )
    .unwrap();
    std::fs::write(
        root.join("report.py"),
        r#"import json,sys
from pathlib import Path
x=json.load(sys.stdin)
loop=x['inputs']['_loop']
round=loop['round']
if round > 1:
    assert loop['previous_review']['feedback'] == 'Add evidence'
    assert Path(loop['previous_candidate']['path']).read_text() == 'draft 1'
Path('report.md').write_text('draft '+str(round))
print('{}')
"#,
    )
    .unwrap();
    std::fs::write(root.join("review.py"), reviewer).unwrap();
    std::fs::write(
        root.join("publish.py"),
        format!(
            r#"import json,sys
from pathlib import Path
x=json.load(sys.stdin)
assert Path(x['inputs']['report']['path']).read_text() == 'draft 2'
p=Path({publish_count})
p.write_text((p.read_text() if p.exists() else '')+'x')
print(json.dumps({{'published':True}}))
"#
        ),
    )
    .unwrap();

    r#"schema_version: 2
name: bounded-review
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
    outputs: {candidate: {type: file, path: report.md, min_bytes: 1}}
  - id: review
    uses: "@evaluation"
    with: {interpreter: python3, script: review.py}
    inputs: {candidate: {from: report.candidate}}
    outputs: {decision: {type: json, pointer: /review}}
    policy: {max_attempts: 2}
  - id: publish
    uses: "@evaluation"
    with: {interpreter: python3, script: publish.py}
    inputs: {report: {from: report.candidate}}
    outputs: {result: {type: json}}
edges: [[research, report], [report, review], [review, publish]]
loops:
  - id: peer-review
    body: [report, review]
    max_rounds: 2
    candidate: {from: report.candidate}
    review: {from: review.decision}
"#
    .into()
}

fn reviewer_script(count_path: String, always_revise: bool) -> String {
    let always_revise = if always_revise { "True" } else { "False" };
    format!(
        r#"import json,sys
from pathlib import Path
p=Path({count_path})
count=int(p.read_text())+1 if p.exists() else 1
p.write_text(str(count))
x=json.load(sys.stdin)
candidate=Path(x['inputs']['candidate']['path']).read_text()
if {always_revise} or candidate == 'draft 1':
    if count == 1 and not {always_revise}:
        review={{'decision':'revise','feedback':'Add evidence','issues':[]}}
    else:
        review={{'decision':'revise','feedback':'Add evidence','issues':[{{'id':'evidence','blocking':True,'message':'Cite the source evidence'}}]}}
else:
    review={{'decision':'accept','feedback':'Complete','issues':[]}}
print(json.dumps({{'review':review}}))
"#
    )
}

async fn loop_state(pool: &sqlx::SqlitePool, run_id: &str) -> Value {
    let checkpoint: String =
        sqlx::query_scalar("SELECT checkpoint_json FROM gg_instances WHERE id=?")
            .bind(run_id)
            .fetch_one(pool)
            .await
            .unwrap();
    serde_json::from_str::<Value>(&checkpoint).unwrap()["state"]["loops"]["peer-review"].clone()
}

#[tokio::test]
async fn reviewer_retries_bad_verdict_then_revises_without_rerunning_research() {
    let root = tempfile::tempdir().unwrap();
    let (service, pool) = service(root.path()).await;
    let review_count = py_path(&root.path().join("review-count"));
    let source = write_fixture(root.path(), &reviewer_script(review_count, false));
    service
        .submit("owner", root.path(), "review-run", &source)
        .await
        .unwrap();
    let view = service.wait("owner", "review-run").await.unwrap();

    assert_eq!(view.status, "succeeded", "{view:?}");
    assert_eq!(view.outputs["review"]["decision"]["decision"], "accept");
    assert_eq!(
        std::fs::read_to_string(root.path().join("research-count")).unwrap(),
        "x"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("review-count")).unwrap(),
        "3"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("publish-count")).unwrap(),
        "x"
    );
    let state = loop_state(&pool, "review-run").await;
    assert_eq!(state["status"], "accepted");
    assert_eq!(state["history"].as_array().unwrap().len(), 2);
    assert_eq!(state["history"][0]["review"]["feedback"], "Add evidence");

    let report = view
        .nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "report")
        .unwrap();
    let report_activations = report["activations"].as_array().unwrap();
    assert_eq!(report_activations.len(), 2);
    assert_eq!(report_activations[0]["round"], 1);
    assert_eq!(report_activations[1]["round"], 2);
    assert_eq!(
        report["activation_id"],
        report_activations[1]["activation_id"]
    );
    let review = view
        .nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "review")
        .unwrap();
    assert_eq!(
        review["activations"][0]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(view.progress["activations_total"], 11);
    assert_eq!(view.progress["loops"]["peer-review"]["status"], "accepted");

    let snapshot = service
        .handle(
            "owner",
            root.path(),
            WorkflowAction::Get {
                run_id: "review-run".into(),
                compact: true,
            },
        )
        .await;
    let graph_nodes = snapshot["data"]["graph"]["nodes"].as_array().unwrap();
    assert_eq!(graph_nodes.len(), 4);
    assert!(
        graph_nodes
            .iter()
            .all(|node| !node["id"].as_str().unwrap().starts_with("__gewu_loop_"))
    );
    assert_eq!(snapshot["data"]["graph"]["loops"][0]["id"], "peer-review");

    for (activation, expected) in [
        (
            report_activations[0]["activation_id"].as_str().unwrap(),
            "draft 1",
        ),
        (
            report_activations[1]["activation_id"].as_str().unwrap(),
            "draft 2",
        ),
    ] {
        let action = serde_json::from_value::<WorkflowAction>(json!({
            "action":"read_output",
            "run_id":"review-run",
            "node":"report",
            "port":"candidate",
            "activation_id":activation,
            "attempt":1,
            "limit":32
        }))
        .unwrap();
        let output = service.handle("owner", root.path(), action).await;
        assert_eq!(output["ok"], true, "{output}");
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(output["data"]["content_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), expected);
        assert_eq!(output["data"]["origin"]["activation_id"], activation);
    }

    let wrong_attempt = serde_json::from_value::<WorkflowAction>(json!({
        "action":"read_output",
        "run_id":"review-run",
        "node":"report",
        "port":"candidate",
        "activation_id":report_activations[0]["activation_id"],
        "attempt":99
    }))
    .unwrap();
    assert_eq!(
        service.handle("owner", root.path(), wrong_attempt).await["ok"],
        false
    );
}

#[tokio::test]
async fn last_revise_fails_the_run_and_does_not_publish_downstream() {
    let root = tempfile::tempdir().unwrap();
    let (service, pool) = service(root.path()).await;
    let review_count = py_path(&root.path().join("review-count"));
    let source = write_fixture(root.path(), &reviewer_script(review_count, true));
    service
        .submit("owner", root.path(), "exhausted-run", &source)
        .await
        .unwrap();
    let view = service.wait("owner", "exhausted-run").await.unwrap();

    assert_eq!(view.status, "failed", "{view:?}");
    assert!(
        view.error
            .as_deref()
            .unwrap_or_default()
            .contains("LOOP_LIMIT_REACHED")
    );
    assert!(!root.path().join("publish-count").exists());
    let state = loop_state(&pool, "exhausted-run").await;
    assert_eq!(state["status"], "exhausted");
    assert_eq!(state["history"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn shipped_review_loop_example_runs_without_model_calls() {
    let root = tempfile::tempdir().unwrap();
    let (service, pool) = service(root.path()).await;
    let examples = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("examples/workflows");
    let source = include_str!("../../examples/workflows/review-loop.yaml");
    service
        .submit("owner", &examples, "example-loop", source)
        .await
        .unwrap();
    let view = service.wait("owner", "example-loop").await.unwrap();
    assert_eq!(view.status, "succeeded", "{view:?}");
    assert_eq!(view.outputs["publish"]["result"]["published"], true);
    assert_eq!(
        loop_state(&pool, "example-loop").await["history"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
