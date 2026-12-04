use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use gewu_core::{
    traits::{LlmProvider, Tool},
    types::{Message, ProviderEvent},
};
use gewu_server::{
    bootstrap::ModelEntry,
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    sync::{Arc, Mutex},
};

struct LocalProvider {
    model: &'static str,
    requests: Arc<Mutex<Vec<Value>>>,
    verdicts: Arc<std::sync::atomic::AtomicUsize>,
}

/// First file with this name under `root`, for asserting restored skill assets.
fn find_file(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    for entry in std::fs::read_dir(root).ok()? {
        let path = entry.ok()?.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name()? == name {
            return Some(path);
        }
    }
    None
}

#[async_trait]
impl LlmProvider for LocalProvider {
    fn build(
        &self,
        messages: &[Message],
        tools: &[Arc<dyn Tool>],
    ) -> Result<Value, Box<dyn Error + Send + Sync>> {
        Ok(
            json!({"model":self.model,"messages":messages,"tools":tools.iter().map(|t| t.name()).collect::<Vec<_>>()}),
        )
    }
    async fn send<'a>(
        &'a self,
        request: Value,
    ) -> Result<
        BoxStream<'a, Result<ProviderEvent, Box<dyn Error + Send + Sync>>>,
        Box<dyn Error + Send + Sync>,
    > {
        self.requests.lock().unwrap().push(request.clone());
        let messages = request["messages"].to_string();
        let events = if messages.contains("USE_FROZEN_SKILL")
            && !messages.contains("<skill_content")
        {
            vec![
                ProviderEvent::ToolCallStart {
                    id: "skill".into(),
                    name: "skill".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "skill".into(),
                    delta: json!({"name":"selected"}).to_string(),
                },
                ProviderEvent::Finish {
                    reason: Some("tool_calls".into()),
                },
            ]
        } else if messages.contains("USE_FROZEN_SKILL") && !messages.contains("ORIGINAL_COMPANION")
        {
            vec![
                ProviderEvent::ToolCallStart {
                    id: "read".into(),
                    name: "read_file".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "read".into(),
                    delta: json!({"file_path":".workflow-skills/selected/notes.txt"}).to_string(),
                },
                ProviderEvent::Finish {
                    reason: Some("tool_calls".into()),
                },
            ]
        } else if messages.contains("Read the accepted candidate report")
            && !messages.contains("\"role\":\"tool\"")
        {
            vec![
                ProviderEvent::ToolCallStart {
                    id: "candidate".into(),
                    name: "read_file".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "candidate".into(),
                    delta: json!({"file_path":"inputs/candidate/report.md"}).to_string(),
                },
                ProviderEvent::Finish {
                    reason: Some("tool_calls".into()),
                },
            ]
        } else if messages.contains("Read the accepted candidate report") {
            assert!(
                messages.contains("# Report"),
                "Reviewer must actually read its staged file"
            );
            let verdict = self
                .verdicts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let review = match verdict {
                0 => json!({"decision":"accept","summary":"one sentence","blocking_issues":[]}),
                1 => json!({"decision":"revise","feedback":"Add evidence","issues":[
                    {"id":"evidence","blocking":true,"message":"Cite the source"}
                ]}),
                _ => json!({"decision":"accept","feedback":"Complete","issues":[]}),
            };
            vec![
                ProviderEvent::ContentDelta {
                    delta: review.to_string(),
                },
                ProviderEvent::Finish { reason: None },
            ]
        } else if (messages.contains("CREATE_REPORT")
            || messages.contains("Synthesize both analyses into report.md"))
            && !messages.contains("\"role\":\"tool\"")
        {
            let content = if messages.contains("CREATE_REPORT") {
                "accepted evidence"
            } else if self.verdicts.load(std::sync::atomic::Ordering::SeqCst) >= 2 {
                "# Report\nEvidence: supplied analyst inputs\nLimitations: fixture reasoning only\n"
            } else {
                "# Report\nDraft awaiting provenance\n"
            };
            vec![
                ProviderEvent::ToolCallStart {
                    id: "write".into(),
                    name: "write_file".into(),
                },
                ProviderEvent::ToolCallDelta {
                    id: "write".into(),
                    delta: json!({"file_path":"report.md","content":content}).to_string(),
                },
                ProviderEvent::Finish {
                    reason: Some("tool_calls".into()),
                },
            ]
        } else {
            vec![
                ProviderEvent::ContentDelta {
                    delta: if messages.contains("BIG_TEXT") {
                        "x".repeat(600000)
                    } else if messages.contains("JSON_FILE_VALUE") {
                        r#"{"file":"ordinary data"}"#.into()
                    } else {
                        "done".into()
                    },
                },
                ProviderEvent::Finish { reason: None },
            ]
        };
        Ok(Box::pin(stream::iter(events.into_iter().map(Ok))))
    }
    async fn list_models(&self) -> Result<Vec<String>, Box<dyn Error + Send + Sync>> {
        Ok(vec!["fixture".into()])
    }
}

async fn fixture(root: &std::path::Path) -> (Arc<WorkflowService>, Arc<Mutex<Vec<Value>>>) {
    fixture_with_skills(root, vec![]).await
}

async fn fixture_with_skills(
    root: &std::path::Path,
    skills: Vec<gewu_tools::SkillInfo>,
) -> (Arc<WorkflowService>, Arc<Mutex<Vec<Value>>>) {
    fixture_with_capacity(root, skills, 4).await
}

async fn fixture_with_capacity(
    root: &std::path::Path,
    skills: Vec<gewu_tools::SkillInfo>,
    capacity: usize,
) -> (Arc<WorkflowService>, Arc<Mutex<Vec<Value>>>) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let requests = Arc::new(Mutex::new(vec![]));
    let verdicts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let entries = ["fixture", "alternate"]
        .into_iter()
        .map(|model| {
            (
                format!("local/{model}"),
                ModelEntry {
                    provider: Arc::new(LocalProvider {
                        model,
                        requests: requests.clone(),
                        verdicts: verdicts.clone(),
                    }),
                    provider_name: "fixture".into(),
                    label: model.into(),
                    context_limit: 10000,
                    default_effort: None,
                    effort_providers: BTreeMap::new(),
                    supports_reasoning_effort: false,
                    configuration_id: format!("endpoint:{model}"),
                },
            )
        })
        .collect();
    let host = WorkflowHost::new(
        pool.clone(),
        ModelCatalog {
            default: "local/fixture".into(),
            entries: Arc::new(entries),
        },
        skills,
        Arc::new(BTreeMap::new()),
        Default::default(),
    );
    (
        WorkflowService::new_with_worker_capacity(
            pool,
            root.join("runs"),
            Arc::new(host),
            capacity,
        )
        .await
        .unwrap(),
        requests,
    )
}

const SOURCE: &str = r#"
schema_version: 1
name: report
nodes:
  - id: write
    uses: "@basic_agent"
    with:
      model: local/fixture
      instructions: FROZEN_INSTRUCTION
      tools: [write_file]
      prompt: CREATE_REPORT
    outputs:
      report: {type: file, path: report.md, min_bytes: 1}
  - id: score
    uses: "@script"
    with: {interpreter: python3, script: score.py}
    inputs:
      report: {from: write.report}
    outputs:
      result: {type: json}
  - id: summarize
    uses: "@basic_agent"
    with: {model: local/fixture, tools: [], prompt: SUMMARIZE}
    inputs:
      score: {from: score.result}
    outputs:
      text: {type: text}
"#;

#[tokio::test]
async fn frozen_yaml_runs_real_agent_tools_then_passes_accepted_file_to_script() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("score.py"), "import sys,json\nx=json.load(sys.stdin)\nassert open(x['inputs']['report']['path']).read()=='accepted evidence'\nprint(json.dumps({'passed':False,'score':0}))").unwrap();
    let (service, requests) = fixture(root.path()).await;
    let preview = service.check(SOURCE, root.path()).unwrap();
    assert_eq!(preview.plan.nodes.len(), 3);
    assert!(requests.lock().unwrap().is_empty());
    assert!(!root.path().join("runs/packages").exists());
    let run = service
        .submit("owner", root.path(), "report-run", SOURCE)
        .await
        .unwrap();
    std::fs::write(root.path().join("score.py"), "raise Exception('changed')").unwrap();
    let result = service.wait("owner", &run.run_id).await.unwrap();
    assert_eq!(result.status, "succeeded", "{:?}", result.error);
    assert_eq!(
        result.outputs["score"]["result"],
        json!({"passed":false,"score":0})
    );
    let requests = requests.lock().unwrap();
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("FROZEN_INSTRUCTION")
    );
    assert_eq!(requests[0]["tools"], json!(["write_file"]));
    let last = requests.last().unwrap().to_string();
    assert!(last.contains("SUMMARIZE") && last.contains("passed"));
    assert!(!root.path().join("report.md").exists());
}

#[tokio::test]
async fn missing_required_output_never_reaches_consumer_and_retry_gets_feedback() {
    let root = tempfile::tempdir().unwrap();
    let (service, requests) = fixture(root.path()).await;
    let source = r#"schema_version: 1
name: reject
nodes:
  - id: missing
    uses: "@basic_agent"
    with: {tools: [], prompt: do not write}
    outputs: {report: {type: file, path: absent.md, min_bytes: 1}}
    policy: {max_attempts: 2}
  - id: forbidden
    uses: "@basic_agent"
    with: {tools: [], prompt: MUST_NOT_RUN}
    inputs: {report: {from: missing.report}}
"#;
    service
        .submit("owner", root.path(), "missing-run", source)
        .await
        .unwrap();
    let result = service.wait("owner", "missing-run").await.unwrap();
    assert_eq!(result.status, "failed");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].to_string().contains("OUTPUT_VALIDATION"));
    assert!(
        requests
            .iter()
            .all(|r| !r.to_string().contains("MUST_NOT_RUN"))
    );
}

#[tokio::test]
async fn reviewer_contract_is_authoritative_and_its_delivery_retries() {
    let root = tempfile::tempdir().unwrap();
    for (name, source) in [
        (
            "start_team.py",
            include_str!("../../examples/workflows/start_team.py"),
        ),
        (
            "score_report.py",
            include_str!("../../examples/workflows/score_report.py"),
        ),
    ] {
        std::fs::write(root.path().join(name), source).unwrap();
    }
    let (service, requests) = fixture(root.path()).await;
    let source = include_str!("../../examples/workflows/team.yaml");
    service
        .submit("owner", root.path(), "verdict-contract", source)
        .await
        .unwrap();
    let view = service.wait("owner", "verdict-contract").await.unwrap();
    assert_eq!(view.status, "succeeded", "{view:?}");
    assert_eq!(view.progress["loops"]["peer-review"]["status"], "accepted");
    assert_eq!(view.progress["total"], 6);
    assert_eq!(
        view.outputs["score"]["result"],
        json!({"passed":true,"score":1})
    );
    for node in ["start", "analyst_a", "analyst_b", "score"] {
        assert_eq!(
            view.nodes
                .as_array()
                .unwrap()
                .iter()
                .find(|n| n["id"] == node)
                .unwrap()["activation_count"],
            1
        );
    }

    let judge = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            let text = request["messages"].to_string();
            text.contains("Read the accepted candidate report")
                && text.contains("\"role\":\"tool\"")
        })
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(judge.len(), 3, "{judge:#?}");
    assert!(
        judge[0].contains("AUTHORITATIVE WORKFLOW LOOP VERDICT CONTRACT")
            && judge[0].contains("blocking")
            && !judge[0].contains("blocking_issues")
            && !judge[0].contains("one sentence"),
        "the reviewer must receive the host contract, not the draft's own example"
    );
    assert!(
        judge[1].contains("LOOP_REVIEW_INVALID")
            && judge[1].contains("complete replacement output, not a patch"),
        "an undeclared reviewer policy must still retry with feedback"
    );
    assert!(judge[2].contains("AUTHORITATIVE WORKFLOW LOOP VERDICT CONTRACT"));
    assert!(judge[2].contains("Evidence: supplied analyst inputs"));
    let reporter = requests
        .lock()
        .unwrap()
        .iter()
        .find(|r| {
            r["messages"]
                .to_string()
                .contains("Synthesize both analyses into report.md")
        })
        .unwrap()
        .to_string();
    assert!(
        reporter.contains("\\\"first\\\":") && reporter.contains("\\\"second\\\":"),
        "Both bound inputs must reach the joined reporter: {reporter}"
    );
}

#[tokio::test]
async fn configured_worker_capacity_decides_whether_parallel_siblings_overlap() {
    for (capacity, overlap) in [(2, true), (1, false)] {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("start.py"),
            "import json,sys\njson.load(sys.stdin)\nprint('{}')\n",
        )
        .unwrap();
        for name in ["a", "b"] {
            std::fs::write(
                root.path().join(format!("{name}.py")),
                format!(
                    "import json,sys,pathlib,time\njson.load(sys.stdin)\nstarted=pathlib.Path({started})\nstarted.write_text('1')\nrelease=pathlib.Path({release})\nend=time.time()+20\nwhile not release.exists():\n    if time.time()>end: raise SystemExit('release never appeared')\n    time.sleep(.02)\nprint('{{}}')\n",
                    started = serde_json::to_string(&root.path().join(format!("{name}-started"))).unwrap(),
                    release = serde_json::to_string(&root.path().join("release")).unwrap(),
                ),
            )
            .unwrap();
        }
        let (service, _requests) = fixture_with_capacity(root.path(), vec![], capacity).await;
        let source = r#"schema_version: 1
name: siblings
entry: start
nodes:
 - id: start
   uses: "@script"
   with: {interpreter: python3, script: start.py}
 - id: a
   uses: "@script"
   with: {interpreter: python3, script: a.py}
 - id: b
   uses: "@script"
   with: {interpreter: python3, script: b.py}
edges: [[start, a], [start, b]]
"#;
        service
            .submit("owner", root.path(), "siblings", source)
            .await
            .unwrap();
        let marker = root.path().join("a-started");
        for _ in 0..300 {
            if marker.exists() && root.path().join("b-started").exists() == overlap {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            marker.exists(),
            "capacity {capacity}: first sibling never started"
        );
        assert_eq!(
            root.path().join("b-started").exists(),
            overlap,
            "capacity {capacity}: sibling overlap must follow the configured budget"
        );
        std::fs::write(root.path().join("release"), "go").unwrap();
        let view = service.wait("owner", "siblings").await.unwrap();
        assert_eq!(view.status, "succeeded", "capacity {capacity}: {view:?}");
    }
}

#[tokio::test]
async fn submit_is_idempotent_but_cannot_change_content_or_owner() {
    let root = tempfile::tempdir().unwrap();
    let (service, _) = fixture(root.path()).await;
    let source = "schema_version: 1\nname: simple\nnodes:\n - id: one\n   uses: \"@basic_agent\"\n   with: {tools: [], prompt: hello}\n";
    let first = service
        .submit("owner", root.path(), "same", source)
        .await
        .unwrap();
    let second = service
        .submit("owner", root.path(), "same", source)
        .await
        .unwrap();
    assert_eq!(first.package_digest, second.package_digest);
    assert!(
        service
            .submit(
                "owner",
                root.path(),
                "same",
                &source.replace("hello", "changed")
            )
            .await
            .is_err()
    );
    assert!(service.get("other-owner", "same").await.is_err());
    service.wait("owner", "same").await.unwrap();
}

#[tokio::test]
async fn json_objects_with_a_file_key_are_not_artifact_references() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("check.py"),"import json,sys\nx=json.load(sys.stdin)\nassert x['inputs']['data']['value']=={'file':'ordinary data'}\nprint('{}')").unwrap();
    let (service, _) = fixture(root.path()).await;
    let source = r#"schema_version: 1
name: json-data
nodes:
 - id: data
   uses: "@basic_agent"
   with: {tools: [], prompt: JSON_FILE_VALUE}
   outputs: {value: {type: json}}
 - id: consumer
   uses: "@script"
   with: {interpreter: python3, script: check.py}
   inputs: {data: {from: data.value}}
"#;
    service
        .submit("owner", root.path(), "json-file-key", source)
        .await
        .unwrap();
    let view = service.wait("owner", "json-file-key").await.unwrap();
    assert_eq!(view.status, "succeeded", "{:?}", view.error);
}

#[tokio::test]
async fn custom_delivery_rejection_retries_before_artifact_publication() {
    let root = tempfile::tempdir().unwrap();
    let count = root.path().join("reviews");
    std::fs::write(root.path().join("validate.py"),"import json,sys\nfrom pathlib import Path\np=Path(sys.argv[1])\nold=int(p.read_text()) if p.exists() else 0\np.write_text(str(old+1))\nprint(json.dumps({'valid':old>0,'violations':[] if old else [{'code':'NEEDS_WORK','path':'report.md','message':'Revise the report','retryable':True}]}))").unwrap();
    let (service, requests) = fixture(root.path()).await;
    let source = format!(
        r#"schema_version: 1
name: validated-report
nodes:
 - id: write
   uses: "@basic_agent"
   with: {{tools: [write_file], prompt: CREATE_REPORT}}
   outputs: {{report: {{type: file, path: report.md, min_bytes: 1}}}}
   policy: {{max_attempts: 2}}
   validation: {{interpreter: python3, script: validate.py, args: [{}]}}
"#,
        serde_json::to_string(&count).unwrap()
    );
    service
        .submit("owner", root.path(), "validated", &source)
        .await
        .unwrap();
    let view = service.wait("owner", "validated").await.unwrap();
    assert_eq!(view.status, "succeeded", "{:?}", view.error);
    let attempts = view.nodes[0]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["receipts"], json!([]));
    assert_eq!(
        attempts[1]["receipts"][0]["artifacts"][0]["path"],
        "report.md"
    );
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.to_string().contains("NEEDS_WORK"))
    );
}

#[tokio::test]
async fn node_timeout_drains_the_script_instead_of_accepting_partial_work() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("wait.py"),
        "import os,time\nopen('pid','w').write(str(os.getpid()))\ntime.sleep(60)\nprint('{}')",
    )
    .unwrap();
    let (service, _) = fixture(root.path()).await;
    let source = "schema_version: 1\nname: timeout\nnodes:\n - id: slow\n   uses: \"@script\"\n   with: {interpreter: python3, script: wait.py}\n   policy: {attempt_timeout_ms: 200}\n";
    service
        .submit("owner", root.path(), "timeout", source)
        .await
        .unwrap();
    let view = service.wait("owner", "timeout").await.unwrap();
    assert_eq!(view.status, "failed", "{:?}", view.error);
    assert!(view.outputs.is_empty());
}

#[tokio::test]
async fn selected_model_and_frozen_skill_companions_reach_actual_requests() {
    let root = tempfile::tempdir().unwrap();
    let skill_root = root.path().join("selected");
    std::fs::create_dir(&skill_root).unwrap();
    std::fs::write(
        skill_root.join("SKILL.md"),
        "---\nname: selected\ndescription: Selected fixture\n---\nORIGINAL_SKILL_BODY",
    )
    .unwrap();
    std::fs::write(skill_root.join("notes.txt"), "ORIGINAL_COMPANION").unwrap();
    let helper = skill_root.join("helper.sh");
    std::fs::write(&helper, "#!/bin/sh\nprintf hello\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let skills = gewu_tools::skill::discover(&[root.path().into()]);
    let (service, requests) = fixture_with_skills(root.path(), skills).await;
    let source = "schema_version: 1\nname: skill-model\nnodes:\n - id: agent\n   uses: \"@basic_agent\"\n   with: {model: local/alternate, skills: [selected], tools: [skill, read_file], prompt: USE_FROZEN_SKILL}\n   outputs: {text: {type: text}}\n";
    let preview = service.check(source, root.path()).unwrap();
    assert_eq!(
        preview.plan.nodes[0].config["resolved"]["request_identity"]["configuration_id"],
        "endpoint:alternate"
    );
    #[cfg(unix)]
    {
        let frozen = &preview.plan.nodes[0].config["resolved"]["skills"][0]["files"]["helper.sh"];
        assert_eq!(frozen["mode"], 0o755);
        assert_eq!(
            frozen["mode"].as_u64().unwrap() & 0o111,
            0o111,
            "Frozen executable bit was lost"
        );
    }
    service
        .submit("owner", root.path(), "skill-model", source)
        .await
        .unwrap();
    std::fs::write(skill_root.join("notes.txt"), "MUTATED_COMPANION").unwrap();
    assert_eq!(
        service.wait("owner", "skill-model").await.unwrap().status,
        "succeeded"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let staged = find_file(&root.path().join("runs/attempts"), "helper.sh")
            .expect("staged skill helper");
        let mode = staged.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "Restored helper is not executable");
        std::process::Command::new(&staged)
            .output()
            .expect("staged helper must be runnable");
    }
    let requests = requests.lock().unwrap();
    assert!(requests.iter().all(|r| r["model"] == "alternate"));
    let final_request = requests.last().unwrap().to_string();
    assert!(
        final_request.contains("ORIGINAL_SKILL_BODY")
            && final_request.contains("ORIGINAL_COMPANION")
    );
    assert!(!final_request.contains("MUTATED_COMPANION"));
}

#[tokio::test]
async fn script_json_strings_are_data_not_agent_text_to_parse_again() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("string.py"),
        "import json\nprint(json.dumps('valid scalar'))",
    )
    .unwrap();
    let (service, _) = fixture(root.path()).await;
    let source = "schema_version: 1\nname: scalar\nnodes:\n - id: scalar\n   uses: \"@script\"\n   with: {interpreter: python3, script: string.py}\n   outputs: {result: {type: json}}\n";
    service
        .submit("owner", root.path(), "scalar", source)
        .await
        .unwrap();
    let view = service.wait("owner", "scalar").await.unwrap();
    assert_eq!(view.status, "succeeded", "{:?}", view.error);
    assert_eq!(view.outputs["scalar"]["result"], "valid scalar");
}

#[tokio::test]
async fn repeated_output_ports_cannot_amplify_a_bounded_response_into_unbounded_state() {
    let root = tempfile::tempdir().unwrap();
    let (service, requests) = fixture(root.path()).await;
    let source = "schema_version: 1\nname: bounded\nnodes:\n - id: agent\n   uses: \"@basic_agent\"\n   with: {tools: [], prompt: BIG_TEXT}\n   policy: {max_attempts: 2}\n   outputs: {a: {type: text}, b: {type: text}, c: {type: text}, d: {type: text}}\n";
    service
        .submit("owner", root.path(), "bounded", source)
        .await
        .unwrap();
    let view = service.wait("owner", "bounded").await.unwrap();
    assert_eq!(view.status, "failed");
    assert!(view.error.unwrap().contains("OUTPUT_LIMIT"));
    assert_eq!(requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn workflow_components_cannot_bypass_their_base_profile_tool_policy() {
    let root = tempfile::tempdir().unwrap();
    let (service, requests) = fixture(root.path()).await;
    let source = "schema_version: 1\nname: read-only\nnodes:\n - id: plan\n   uses: \"@basic_agent\"\n   with: {base: plan, tools: [write_file], prompt: forbidden write}\n";
    assert!(service.check(source, root.path()).is_err());
    let default = service
        .check(&source.replace("tools: [write_file], ", ""), root.path())
        .unwrap();
    assert!(
        default.plan.nodes[0].config["resolved"]["tools"]
            .get("write_file")
            .is_none()
    );
    assert!(requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn frozen_binary_skill_resources_use_compact_byte_encoding() {
    let root = tempfile::tempdir().unwrap();
    let skill = root.path().join("selected");
    std::fs::create_dir(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: selected\n---\nA binary companion.",
    )
    .unwrap();
    std::fs::write(skill.join("blob.bin"), vec![42u8; 256 * 1024]).unwrap();
    let (service, _) = fixture_with_skills(
        root.path(),
        gewu_tools::skill::discover(&[root.path().into()]),
    )
    .await;
    let source = "schema_version: 1\nname: binary-skill\nnodes:\n - id: agent\n   uses: \"@basic_agent\"\n   with: {skills: [selected], tools: [skill], prompt: describe}\n";
    let package = service.check(source, root.path()).unwrap();
    let blob = &package.plan.nodes[0].config["resolved"]["skills"][0]["files"]["blob.bin"];
    assert!(
        blob["data"].is_string(),
        "Frozen bytes must not expand into one JSON value per byte"
    );
    assert!(serde_json::to_vec(&package).unwrap().len() < 500000);
}

#[tokio::test]
async fn output_schema_keeps_its_own_reference_root_and_draft() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(
        root.path().join("extra.py"),
        "print('{\"unexpected\":1}')\n",
    )
    .unwrap();
    let (service, _) = fixture(root.path()).await;
    let schema = json!({
        "$schema":"https://json-schema.org/draft/2020-12/schema",
        "$defs":{"v":{"type":"object"}},
        "$ref":"#/$defs/v",
        "unevaluatedProperties":false
    });
    let source = format!(
        "schema_version: 1\nname: schema\nnodes:\n - id: a\n   uses: \"@script\"\n   with: {{interpreter: python3, script: extra.py}}\n   outputs: {{result: {{type: json, schema: {}}}}}\n",
        schema
    );
    let package = service.check(&source, root.path()).unwrap();
    assert_eq!(
        package.plan.nodes[0].config["node"]["outputs"]["result"]["schema"]["$ref"],
        "#/$defs/v"
    );
    service
        .submit("owner", root.path(), "schema", &source)
        .await
        .unwrap();
    let view = service.wait("owner", "schema").await.unwrap();
    assert_eq!(
        view.status, "failed",
        "unevaluated properties must be rejected: {:?}",
        view.error
    );
    assert!(view.error.unwrap().contains("OUTPUT_VALIDATION"));
}

#[tokio::test]
async fn selected_skill_snapshots_reject_oversized_directory_trees() {
    for deep in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let skill = root.path().join("selected");
        std::fs::create_dir(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: selected\n---\nBounded.").unwrap();
        let skills = gewu_tools::skill::discover(&[root.path().into()]);
        if deep {
            let mut path = skill;
            for _ in 0..20 {
                path = path.join("deep");
                std::fs::create_dir(&path).unwrap();
            }
        } else {
            for index in 0..300 {
                std::fs::write(skill.join(format!("{index}.txt")), "x").unwrap();
            }
        }
        let (service, _) = fixture_with_skills(root.path(), skills).await;
        let source = "schema_version: 1\nname: bounded-skill\nnodes:\n - id: agent\n   uses: \"@basic_agent\"\n   with: {skills: [selected], tools: [skill], prompt: describe}\n";
        assert!(
            service.check(source, root.path()).is_err(),
            "Unbounded skill snapshot accepted (deep={deep})"
        );
    }
}
