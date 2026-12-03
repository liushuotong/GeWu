use gewu_core::{traits::Tool, types::ToolContext};
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService, WorkflowTool},
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};

async fn fixture() -> (
    Arc<WorkflowService>,
    Arc<WorkflowTool>,
    sqlx::SqlitePool,
    tempfile::TempDir,
) {
    let root = tempfile::tempdir().unwrap();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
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
    let service = WorkflowService::new(pool.clone(), root.path().join("runs"), Arc::new(host))
        .await
        .unwrap();
    let tool = Arc::new(WorkflowTool {
        service: service.clone(),
        workspace: root.path().into(),
    });
    std::fs::write(root.path().join("quiet.py"), "print('{}')").unwrap();
    (service, tool, pool, root)
}

#[tokio::test]
async fn a_finished_workflow_publishes_once_to_its_initiating_session_and_persists_unread() {
    let (service, tool, pool, root) = fixture().await;
    let (sender, _) = tokio::sync::broadcast::channel(8);
    service.set_notification_sender(sender.clone());
    let mut completions = sender.subscribe();
    let source = "schema_version: 1\nname: notify\nnodes:\n - id: score\n   uses: '@evaluation'\n   with: {interpreter: python3, script: quiet.py}\n";
    tool.execute(
        serde_json::json!({"action":"submit","run_id":"notify-run","source":source}),
        &ToolContext::new("origin-session", "origin-message"),
    )
    .await
    .unwrap();
    let completion = tokio::time::timeout(Duration::from_secs(30), completions.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completion.session_id, "origin-session");
    assert_eq!(completion.run_id, "notify-run");
    assert_eq!(completion.outcome, "accepted");
    assert!(completion.summary.contains("notify"));
    assert_eq!(completion.notification_id, "notify-run");

    let unread = gewu_storage::workflows::unread_notifications(&pool, "origin-session")
        .await
        .unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].notification_id, "notify-run");
    assert_eq!(unread[0].payload["outcome"], "accepted");
    assert!(
        gewu_storage::workflows::mark_notification_read(&pool, "notify-run")
            .await
            .unwrap()
    );
    assert!(
        gewu_storage::workflows::unread_notifications(&pool, "origin-session")
            .await
            .unwrap()
            .is_empty()
    );
    std::fs::remove_dir_all(root.path()).ok();
}

#[tokio::test]
async fn a_workflow_without_an_initiating_session_does_not_invent_a_recipient() {
    let (service, tool, pool, root) = fixture().await;
    let (sender, _) = tokio::sync::broadcast::channel(8);
    service.set_notification_sender(sender.clone());
    let mut completions = sender.subscribe();
    let source = "schema_version: 1\nname: headless\nnodes:\n - id: score\n   uses: '@evaluation'\n   with: {interpreter: python3, script: quiet.py}\n";
    tool.execute(
        serde_json::json!({"action":"submit","run_id":"headless-run","source":source}),
        &ToolContext::new("", ""),
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(500), completions.recv())
            .await
            .is_err(),
        "headless runs must not broadcast to an invented session"
    );
    assert!(
        gewu_storage::workflows::unread_notifications(&pool, "")
            .await
            .unwrap()
            .is_empty()
    );
    std::fs::remove_dir_all(root.path()).ok();
}
