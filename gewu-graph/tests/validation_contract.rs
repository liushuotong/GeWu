use gewu_graph::{GraphError, NodeResult, State, StateGraph};
use gewu_graph::{
    runtime::NodeContext,
    validation::{ArtifactContract, OutputContract, OutputValidator},
};

struct ExternalEvidence(std::sync::Arc<std::sync::atomic::AtomicBool>);
#[async_trait::async_trait]
impl OutputValidator for ExternalEvidence {
    async fn validate(
        &self,
        candidate: &Value,
        context: &NodeContext,
    ) -> Result<gewu_graph::validation::ValidationReceipt, Vec<gewu_graph::validation::Violation>>
    {
        OutputContract::default()
            .bind()
            .unwrap()
            .validate(candidate, context)
            .await
    }
    async fn verify_reuse(&self, _: &Value, _: &NodeContext) -> Result<(), GraphError> {
        if self.0.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(GraphError::ExecutionError(
                "external evidence changed".into(),
            ))
        }
    }
}

#[tokio::test]
async fn reusing_a_completed_graph_rechecks_external_evidence_without_rerunning_the_node() {
    let valid = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut graph = StateGraph::<Report>::new();
    graph.add_node("report", move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
        async { NodeResult::Partial(json!({"report":{"passed":false}})) }
    });
    graph
        .add_output_validator("report", Arc::new(ExternalEvidence(valid.clone())))
        .unwrap();
    graph.set_entry_point("report");
    let runtime = gewu_graph::runtime::GraphRuntime::new(graph.compile());
    runtime
        .run("external-evidence", Report::default())
        .await
        .unwrap();
    valid.store(false, Ordering::SeqCst);
    assert!(runtime.resume("external-evidence").await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Report(Value);

impl State for Report {
    type Partial = Value;
    fn merge(&self, update: Value) -> Self {
        Self(update)
    }
}

fn contract() -> OutputContract {
    OutputContract {
        pointer: "/report".into(),
        schema: Some(
            json!({"type":"object","required":["passed"],"properties":{"passed":{"type":"boolean"}}}),
        ),
        ..Default::default()
    }
}

#[tokio::test]
async fn invalid_report_never_reaches_a_consumer() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut graph = StateGraph::<Report>::new();
    graph.add_node("report", |_| async {
        NodeResult::Partial(json!({"report":{"passed":"yes"}}))
    });
    graph.set_output_contract("report", contract()).unwrap();
    let observed = calls.clone();
    graph.add_node("consumer", move |_| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            NodeResult::Partial(json!({}))
        }
    });
    graph.set_entry_point("report");
    graph.add_edge("report", "consumer");
    assert!(matches!(graph.compile().ainvoke(Report::default()).await,
        Err(GraphError::NodeFailed {code, ..}) if code == "OUTPUT_VALIDATION"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_valid_negative_verdict_is_accepted_without_retry() {
    let mut graph = StateGraph::<Report>::new();
    graph.add_node_with_context("report", |_, ctx| async move {
        assert_eq!(ctx.attempt, 1);
        assert!(!ctx.activation_id.is_empty());
        NodeResult::Partial(json!({"report":{"passed":false}}))
    });
    graph.set_output_contract("report", contract()).unwrap();
    graph.set_entry_point("report");
    assert_eq!(
        graph.compile().ainvoke(Report::default()).await.unwrap().0,
        json!({"report":{"passed":false}})
    );
}

#[test]
fn binding_rejects_remote_references_and_unsupported_schema_drafts() {
    let mut graph = StateGraph::<Report>::new();
    graph.add_node("report", |_| async { NodeResult::Partial(json!({})) });
    for schema in [
        json!({"$ref":"https://example.test/schema"}),
        json!({"$schema":"unknown"}),
    ] {
        assert!(
            graph
                .set_output_contract(
                    "report",
                    OutputContract {
                        schema: Some(schema),
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }
}

#[tokio::test]
async fn invalid_send_payload_cannot_expand_tasks_and_custom_events_are_not_outputs() {
    for custom in [false, true] {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let mut graph = StateGraph::<Report>::new();
        graph.add_node("report", move |_| async move {
            if custom {
                NodeResult::Custom(json!({"report":{"passed":true}}))
            } else {
                NodeResult::Send(vec![gewu_graph::GraphSend(
                    "consumer".into(),
                    Report::default(),
                )])
            }
        });
        graph.add_node("consumer", move |_| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({}))
            }
        });
        graph.set_output_contract("report", contract()).unwrap();
        graph.set_entry_point("report");
        graph.add_edge("report", "consumer");
        assert!(graph.compile().ainvoke(Report::default()).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn artifacts_are_published_and_reuse_detects_corrupt_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("report.json"), b"{\"passed\":false}").unwrap();
    let output = dir.path().join("published");
    let context = NodeContext {
        work_dir: Some(work),
        output_dir: Some(output.clone()),
        ..Default::default()
    };
    let validator = OutputContract {
        artifacts: vec![ArtifactContract {
            path: "report.json".into(),
            min_bytes: 1,
            max_bytes: Some(1024),
            sha256: None,
            schema: Some(json!({"type":"object","required":["passed"]})),
        }],
        ..Default::default()
    }
    .bind()
    .unwrap();
    let receipt = validator.validate(&json!({}), &context).await.unwrap();
    assert_eq!(
        std::fs::read(output.join("report.json")).unwrap(),
        b"{\"passed\":false}"
    );
    receipt.verify(&json!({}), &output).unwrap();
    let file = output.join("report.json");
    let mut permissions = std::fs::metadata(&file).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o600);
    }
    std::fs::set_permissions(&file, permissions).unwrap();
    std::fs::write(&file, b"tampered").unwrap();
    assert!(receipt.verify(&json!({}), &output).is_err());
}

#[tokio::test]
async fn artifact_contract_rejects_missing_invalid_json_wrong_hash_and_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    let context = NodeContext {
        work_dir: Some(dir.path().into()),
        output_dir: Some(dir.path().join("published")),
        ..Default::default()
    };
    let file = dir.path().join("report.json");
    let spec = ArtifactContract {
        path: "report.json".into(),
        min_bytes: 1,
        max_bytes: Some(100),
        sha256: None,
        schema: Some(json!({"type":"object"})),
    };
    let validate = |spec| {
        OutputContract {
            artifacts: vec![spec],
            ..Default::default()
        }
        .bind()
        .unwrap()
    };
    assert!(
        validate(spec.clone())
            .validate(&json!({}), &context)
            .await
            .is_err()
    );
    std::fs::write(&file, "not json").unwrap();
    assert!(
        validate(spec.clone())
            .validate(&json!({}), &context)
            .await
            .is_err()
    );
    std::fs::write(&file, "{}").unwrap();
    let mut wrong_hash = spec.clone();
    wrong_hash.sha256 = Some("0".repeat(64));
    assert!(
        validate(wrong_hash)
            .validate(&json!({}), &context)
            .await
            .is_err()
    );
    #[cfg(unix)]
    {
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &file).unwrap();
        assert!(validate(spec).validate(&json!({}), &context).await.is_err());
    }
}

struct InvalidReceipt;
#[async_trait::async_trait]
impl OutputValidator for InvalidReceipt {
    async fn validate(
        &self,
        _: &Value,
        _: &NodeContext,
    ) -> Result<gewu_graph::validation::ValidationReceipt, Vec<gewu_graph::validation::Violation>>
    {
        Ok(gewu_graph::validation::ValidationReceipt {
            validator: "invalid@1".into(),
            output_sha256: "0".repeat(64),
            artifacts: Vec::new(),
            evidence: Value::Null,
        })
    }
}

#[tokio::test]
async fn an_inconsistent_custom_receipt_is_rejected_before_acceptance() {
    use gewu_graph::{
        runtime::GraphRuntime,
        store::{GraphStore, memory::MemoryStore},
    };
    let mut graph = StateGraph::<Report>::new();
    graph.add_node("report", |_| async {
        NodeResult::Partial(json!({"passed":false}))
    });
    graph
        .add_output_validator("report", Arc::new(InvalidReceipt))
        .unwrap();
    graph.set_entry_point("report");
    let store = Arc::new(MemoryStore::default());
    assert!(
        GraphRuntime::new(graph.compile())
            .with_store(store.clone())
            .run("bad_receipt", Report::default())
            .await
            .is_err()
    );
    let instance = store.get("bad_receipt").await.unwrap();
    assert!(
        instance
            .activations
            .values()
            .all(|activation| activation.status != "accepted")
    );
}

#[tokio::test]
async fn resuming_a_completed_instance_checks_artifacts_without_recalling_the_producer() {
    use gewu_graph::runtime::{GraphRuntime, RuntimeOptions};
    let root = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut graph = StateGraph::<Report>::new();
    graph.add_node_with_context("report", move |_, context| {
        let (observed, sender) = (observed.clone(), sender.clone());
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            tokio::fs::write(
                context.work_dir.as_ref().unwrap().join("report.txt"),
                "original",
            )
            .await
            .unwrap();
            sender.send(context.output_dir.unwrap()).unwrap();
            NodeResult::Partial(json!({"passed":false}))
        }
    });
    graph
        .set_output_contract(
            "report",
            OutputContract {
                artifacts: vec![ArtifactContract {
                    path: "report.txt".into(),
                    min_bytes: 1,
                    max_bytes: Some(100),
                    sha256: None,
                    schema: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("report");
    let runtime = GraphRuntime::new(graph.compile()).with_options(RuntimeOptions {
        workspace_root: Some(root.path().into()),
        ..Default::default()
    });
    runtime.run("reuse", Report::default()).await.unwrap();
    let file = receiver.recv().await.unwrap().join("report.txt");
    let mut permissions = std::fs::metadata(&file).unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o600);
    }
    std::fs::set_permissions(&file, permissions).unwrap();
    std::fs::write(file, "corrupted").unwrap();
    assert!(runtime.resume("reuse").await.is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
