use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

#[tokio::test]
async fn running_a_revision_guards_resources_and_retries_the_original_package() {
    let root = tempfile::tempdir().unwrap();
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
    let service = WorkflowService::new(pool, root.path().join("runs"), Arc::new(host))
        .await
        .unwrap();
    let source = "schema_version: 1\nname: run-revision\nnodes:\n - id: score\n   uses: '@evaluation'\n   with: {interpreter: python3, script: score.py}\n   outputs: {result: {type: json}}\n";
    std::fs::write(root.path().join("workflow.yaml"), source).unwrap();
    std::fs::write(root.path().join("score.py"), "print('{\"score\":1}')").unwrap();
    async fn call(service: &Arc<WorkflowService>, root: &std::path::Path, args: Value) -> Value {
        let action = serde_json::from_value::<WorkflowAction>(args);
        assert!(action.is_ok(), "{action:?}");
        service.handle("owner", root, action.unwrap()).await
    }
    assert_eq!(call(&service,root.path(),json!({"action":"apply","workflow_id":"flow","source_path":"workflow.yaml","expected_revision":0})).await["ok"],true);
    let check = call(
        &service,
        root.path(),
        json!({"action":"check_definition","workflow_id":"flow","revision":1}),
    )
    .await;
    assert_eq!(check["data"]["execution_check"], "ready", "{check}");
    let args = json!({"action":"run","workflow_id":"flow","revision":1,"run_id":"first","expected_package_digest":check["data"]["package_digest"]});
    std::fs::write(root.path().join("score.py"), "print('{\"score\":2}')").unwrap();
    let drift = call(&service, root.path(), args).await;
    assert_eq!(drift["error"]["code"], "PACKAGE_CHANGED", "{drift}");
    let check = call(
        &service,
        root.path(),
        json!({"action":"check_definition","workflow_id":"flow","revision":1}),
    )
    .await;
    let args = json!({"action":"run","workflow_id":"flow","revision":1,"run_id":"first","expected_package_digest":check["data"]["package_digest"]});
    let run = call(&service, root.path(), args.clone()).await;
    assert_eq!(run["ok"], true, "{run}");
    assert_eq!(
        service.wait("owner", "first").await.unwrap().outputs["score"]["result"]["score"],
        2
    );
    std::fs::remove_file(root.path().join("score.py")).unwrap();
    assert_eq!(
        call(&service, root.path(), args).await["ok"],
        true,
        "idempotent run must not recapture resources"
    );
    let got = call(
        &service,
        root.path(),
        json!({"action":"get","run_id":"first","compact":true}),
    )
    .await;
    assert_eq!(got["data"]["definition"]["workflow_id"], "flow");
    assert_eq!(got["data"]["graph"]["nodes"][0]["id"], "score");
    assert!(got["data"].get("package").is_none());
}
