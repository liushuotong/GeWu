use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

async fn fixture(root: &std::path::Path) -> Arc<WorkflowService> {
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
    WorkflowService::new(pool, root.join("runs"), Arc::new(host))
        .await
        .unwrap()
}

const SOURCE: &str = "schema_version: 1\nname: demo\nnodes:\n - id: start\n   uses: '@evaluation'\n   with: {interpreter: python3, script: a.py}\n - id: left\n   uses: '@evaluation'\n   with: {interpreter: python3, script: a.py}\n - id: right\n   uses: '@evaluation'\n   with: {interpreter: python3, script: a.py}\n - id: join\n   uses: '@evaluation'\n   with: {interpreter: python3, script: a.py}\nedges: [[start,left],[start,right],[left,join],[right,join]]\n";

#[tokio::test]
async fn preview_draws_a_missing_resource_without_executing_or_saving() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path()).await;
    let action =
        serde_json::from_value::<WorkflowAction>(json!({"action":"preview","source":SOURCE}));
    assert!(action.is_ok(), "preview must be discoverable: {action:?}");
    let result = service.handle("owner", root.path(), action.unwrap()).await;
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        result["data"]["graph"]["nodes"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        result["data"]["graph"]["edges"].as_array().unwrap().len(),
        4
    );
    assert_eq!(result["data"]["execution_check"], "not_checked");
    assert!(!root.path().join("runs").exists());
    let list = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value(json!({"action":"list"})).unwrap(),
        )
        .await;
    assert_eq!(list["data"]["runs"], json!([]));
}

#[tokio::test]
async fn strict_check_names_the_missing_resource_and_field() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path()).await;
    for (source, field, resource) in [
        (SOURCE.to_string(), "nodes[0].with.script", "a.py"),
        (
            SOURCE.replace("python3", "gewu-nonexistent-interpreter"),
            "nodes[0].with.interpreter",
            "gewu-nonexistent-interpreter",
        ),
    ] {
        let result = service
            .handle(
                "owner",
                root.path(),
                WorkflowAction::Check {
                    source,
                    base_dir: None,
                },
            )
            .await;
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"]["path"], field, "{result}");
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap()
                .contains(resource),
            "{result}"
        );
    }
}

#[tokio::test]
async fn preview_rejects_invalid_topology() {
    let root = tempfile::tempdir().unwrap();
    let service = fixture(root.path()).await;
    for source in [
        "invalid: true".to_string(),
        SOURCE.replace("[right,join]", "[join,start]"),
    ] {
        let action: Result<WorkflowAction, _> =
            serde_json::from_value(json!({"action":"preview","source":source}));
        assert!(action.is_ok());
        let result: Value = service.handle("owner", root.path(), action.unwrap()).await;
        assert_eq!(result["ok"], false, "{result}");
    }
}
