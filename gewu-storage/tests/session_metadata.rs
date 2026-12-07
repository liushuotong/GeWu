use gewu_core::traits::{Memory, SessionStateStore};
use gewu_core::types::{ContentPart, Message};
use gewu_storage::{SqliteMemory, SqliteSessionStateStore};
use sqlx::sqlite::SqlitePoolOptions;

#[tokio::test]
async fn session_metadata_preserves_activity_counts_and_child_filtering() -> anyhow::Result<()> {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    for (id, time) in [("older", 100), ("newer", 200), ("child", 300)] {
        let mut memory = SqliteMemory::new(pool.clone(), id.into()).await?;
        memory
            .add_message(Message::User {
                content: vec![ContentPart::Text { text: id.into() }],
            })
            .await;
        sqlx::query("UPDATE memory_messages SET created_at = ? WHERE session_id = ?")
            .bind(time)
            .bind(id)
            .execute(&pool)
            .await?;
    }
    gewu_storage::record_subagent_session(&pool, "child", "newer", "explore").await?;
    let state = SqliteSessionStateStore::new(pool.clone());
    state
        .save("older", "gewu.session.title", "Saved name".into())
        .await?;
    state
        .save("older", "gewu.plugin.session", "50".into())
        .await?;
    let sessions = serde_json::to_value(gewu_storage::list_sessions(&pool).await?)?;
    assert_eq!(sessions[0]["session_id"], "newer");
    assert_eq!(sessions[0]["updated_at_ms"], 200_000);
    assert_eq!(sessions[1]["updated_at_ms"], 100_000);
    assert_eq!(sessions[1]["title"], "Saved name");
    assert_eq!(sessions[1]["message_count"], 1);
    assert_eq!(sessions.as_array().unwrap().len(), 2);
    Ok(())
}
