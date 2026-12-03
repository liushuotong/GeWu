use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

async fn fixture(pool: sqlx::SqlitePool, root: &std::path::Path) -> Arc<WorkflowService> {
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
async fn call(service: &Arc<WorkflowService>, root: &std::path::Path, args: Value) -> Value {
    let action = serde_json::from_value::<WorkflowAction>(args);
    assert!(action.is_ok(), "missing definition action: {action:?}");
    service.handle("owner", root, action.unwrap()).await
}
const SOURCE: &str = "schema_version: 1\nname: draft\nnodes:\n - id: score\n   uses: '@evaluation'\n   with: {interpreter: python3, script: score.py}\n   outputs: {result: {type: json}}\n";

#[tokio::test]
async fn revisions_are_immutable_idempotent_and_conflict_checked() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = fixture(pool.clone(), root.path()).await;
    std::fs::create_dir(root.path().join("flow")).unwrap();
    std::fs::write(root.path().join("flow/workflow.yaml"), SOURCE).unwrap();
    let args = json!({"action":"apply","workflow_id":"draft","source_path":"flow/workflow.yaml","expected_revision":0});
    let first = call(&service, root.path(), args.clone()).await;
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["data"]["revision"], 1);
    assert_eq!(
        call(&service, root.path(), args.clone()).await["data"]["revision"],
        1
    );
    std::fs::write(
        root.path().join("flow/workflow.yaml"),
        SOURCE.replace("draft", "changed"),
    )
    .unwrap();
    let stale = call(&service, root.path(), args).await;
    assert_eq!(stale["error"]["code"], "REVISION_CONFLICT", "{stale}");
    let args = json!({"action":"apply","workflow_id":"draft","source_path":"flow/workflow.yaml","expected_revision":1});
    let (a, b) = tokio::join!(
        call(&service, root.path(), args.clone()),
        call(&service, root.path(), args)
    );
    assert_eq!(a["data"]["revision"], 2);
    assert_eq!(b["data"]["revision"], 2);
    let restored = fixture(pool, root.path()).await;
    let old = call(
        &restored,
        root.path(),
        json!({"action":"read_definition","workflow_id":"draft","revision":1,"limit":12}),
    )
    .await;
    assert_eq!(old["data"]["bytes"], SOURCE.len());
    assert_eq!(old["data"]["next_cursor"], 12);
    let current = call(
        &restored,
        root.path(),
        json!({"action":"get_definition","workflow_id":"draft"}),
    )
    .await;
    assert_eq!(current["data"]["revision"], 2);
    assert_eq!(current["data"]["base_dir"], "flow");
    let foreign = restored
        .handle(
            "foreign",
            root.path(),
            serde_json::from_value(json!({"action":"get_definition","workflow_id":"draft"}))
                .unwrap(),
        )
        .await;
    assert_eq!(foreign["ok"], false);
    let checked = call(
        &restored,
        root.path(),
        json!({"action":"check_definition","workflow_id":"draft","revision":2}),
    )
    .await;
    assert_eq!(checked["data"]["execution_check"], "blocked", "{checked}");
    assert_eq!(checked["data"]["graph"]["nodes"][0]["id"], "score");
    assert!(!root.path().join("runs").exists());
}

#[tokio::test]
async fn apply_rejects_escape_and_symlink_paths_without_creating_a_definition() {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let service = fixture(pool, root.path()).await;
    std::fs::write(root.path().join("real.yaml"), SOURCE).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.path().join("real.yaml"), root.path().join("link.yaml"))
        .unwrap();
    for path in ["../real.yaml", "/real.yaml", "link.yaml"] {
        let result = call(
            &service,
            root.path(),
            json!({"action":"apply","workflow_id":"bad","source_path":path,"expected_revision":0}),
        )
        .await;
        assert_eq!(result["ok"], false, "{result}");
    }
    assert_eq!(
        call(&service, root.path(), json!({"action":"list_definitions"})).await["data"]["definitions"],
        json!([])
    );
}
