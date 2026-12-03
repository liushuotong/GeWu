//! Event byte budgets and historical redaction against the real workflow store.
use base64::{Engine, engine::general_purpose::STANDARD};
use gewu_core::redaction::register_secret;
use gewu_protocol::workflow::WorkflowAction;
use gewu_server::{
    registry::ModelCatalog,
    workflows::{WorkflowHost, WorkflowService},
};
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

#[tokio::test]
async fn event_pages_are_byte_bounded_and_saved_tool_details_redact_nested_secrets() {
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
    let service = WorkflowService::new(pool.clone(), root.path().join("runs"), Arc::new(host))
        .await
        .unwrap();
    std::fs::write(root.path().join("a.py"), "print('{}')").unwrap();
    service.submit("owner",root.path(),"bounded","schema_version: 1\nname: bounded\nnodes:\n - id: a\n   uses: '@evaluation'\n   with: {interpreter: python3, script: a.py}\n").await.unwrap();
    service.wait("owner", "bounded").await.unwrap();
    let a: String = sqlx::query_scalar("SELECT id FROM gg_activations WHERE instance_id='bounded'")
        .fetch_one(&pool)
        .await
        .unwrap();
    for seq in 100..300 {
        let event = json!({"seq":seq,"id":format!("fixture-{seq}"),"kind":"observation","activation_id":a,"node":"a","attempt":1,"at_ms":1,"data":{"type":"content_delta","text":"测序".repeat(680)}});
        sqlx::query("INSERT INTO gg_events VALUES ('bounded',?,?,?)")
            .bind(seq)
            .bind(format!("fixture-{seq}"))
            .bind(event.to_string())
            .execute(&pool)
            .await
            .unwrap();
    }
    let page = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value::<WorkflowAction>(
                json!({"action":"events","run_id":"bounded","after":99,"limit":200}),
            )
            .unwrap(),
        )
        .await;
    assert_eq!(page["ok"], true, "{page}");
    assert!(page.to_string().len() <= 256 * 1024);
    assert_eq!(page["data"]["has_more"], true);
    let items = page["data"]["items"].as_array().unwrap();
    assert!(items.len() < 200);
    assert_eq!(items[0]["data"]["text"], "测序".repeat(680));
    let cursor = items.last().unwrap()["seq"].as_u64().unwrap();
    let next = service
        .handle(
            "owner",
            root.path(),
            serde_json::from_value::<WorkflowAction>(
                json!({"action":"events","run_id":"bounded","after":cursor,"limit":200}),
            )
            .unwrap(),
        )
        .await;
    assert_eq!(next["data"]["items"][0]["seq"], cursor + 1);
    // History responses must redact JSON inside a JSON string as well.
    register_secret("historical-config-secret");
    gewu_storage::SqliteMemory::new(pool.clone(), "history-bounds".into())
        .await
        .unwrap();
    gewu_storage::record_subagent_session(&pool, "history-bounds", "bounded", "explore")
        .await
        .unwrap();
    let link = json!({"seq":400,"id":"link","kind":"observation","activation_id":a,"node":"a","attempt":1,"at_ms":1,"data":{"kind":"owned_resource","receipt":{"kind":"agent","session_id":"history-bounds"}}});
    sqlx::query("INSERT INTO gg_events VALUES ('bounded',400,'link',?)")
        .bind(link.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let tool = json!({"role":"tool","tool_name":"read_file","content":json!({"output":"{\"api_key\":\"nested-unregistered\"}","other":"historical-config-secret"}).to_string()});
    let id =
        sqlx::query("INSERT INTO memory_messages(session_id,content) VALUES ('history-bounds',?)")
            .bind(tool.to_string())
            .execute(&pool)
            .await
            .unwrap()
            .last_insert_rowid();
    let out=service.handle("owner",root.path(),serde_json::from_value::<WorkflowAction>(json!({"action":"read_trace_output","run_id":"bounded","activation_id":a,"attempt":1,"reference":{"kind":"message","message_id":id}})).unwrap()).await;
    assert_eq!(out["ok"], true, "{out}");
    let text = String::from_utf8(
        STANDARD
            .decode(out["data"]["content_base64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(!text.contains("nested-unregistered"));
    assert!(!text.contains("historical-config-secret"));
}
