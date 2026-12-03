#![cfg(feature = "sqlite")]

#[tokio::test]
async fn sqlite_store_can_be_initialized_by_a_host_worker() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect("sqlite::memory:")
        .await
        .unwrap();
    tokio::spawn(async move {
        gewu_graph::store::sqlite::SqliteStore::new(pool)
            .await
            .unwrap();
    })
    .await
    .unwrap();
}
