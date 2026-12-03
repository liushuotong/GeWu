#![cfg(feature = "sqlite")]
mod support;

use gewu_graph::{
    runtime::GraphRuntime,
    store::{GraphStore, Settlement, StoreCommand, memory::MemoryStore, sqlite::SqliteStore},
};
use serde_json::json;
use std::sync::Arc;
use support::{Data, graph, pool};

fn success() -> Settlement {
    Settlement {
        output: Some(json!({"Node":{"Partial":{"value":7}}})),
        candidate: Some(json!({"value":7})),
        receipts: vec![],
        error: None,
        retry_at_ms: None,
        cleanup_required: false,
    }
}

async fn claim(
    store: &dyn GraphStore,
    id: &str,
    activation: &str,
    now: i64,
) -> gewu_graph::store::StoreReply {
    store
        .apply(
            id,
            StoreCommand::Claim {
                deadline_ms: None,
                activation_id: activation.into(),
                now_ms: now,
                lease_until_ms: now + 100,
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn host_transaction_commits_graph_and_domain_rows_on_one_connection() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool(&dir.path().join("graph.db")).await;
    sqlx::query("CREATE TABLE host_submissions (id TEXT PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO _sqlx_migrations VALUES (99)")
        .execute(&pool)
        .await
        .unwrap();
    let store = SqliteStore::new(pool.clone()).await.unwrap();
    let instance = GraphRuntime::new(graph())
        .prepare("atomic", Data(json!({})))
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO host_submissions VALUES ('atomic')")
        .execute(&mut *tx)
        .await
        .unwrap();
    store.create_in(&mut tx, &instance).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(store.get("atomic").await.is_err());
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("INSERT INTO host_submissions VALUES ('atomic')")
        .execute(&mut *tx)
        .await
        .unwrap();
    store.create_in(&mut tx, &instance).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.get("atomic").await.unwrap().frontier.len(), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        99
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM gg_schema_migrations")
            .fetch_one(&pool)
            .await
            .unwrap(),
        3
    );
    assert!(SqliteStore::new(pool.clone()).await.is_ok());
}

#[tokio::test]
async fn two_sqlite_claimants_cannot_run_one_activation_and_replay_is_fenced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let first = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let second = SqliteStore::new(pool(&path).await).await.unwrap();
    GraphRuntime::new(graph())
        .with_store(first.clone())
        .create("claim", Data(json!({})))
        .await
        .unwrap();
    let record = first.get("claim").await.unwrap();
    let activation = &record.frontier[0];
    let now = record.created_ms;
    let (a, b) = tokio::join!(
        claim(&*first, "claim", activation, now),
        claim(&second, "claim", activation, now)
    );
    assert_eq!(
        usize::from(a.claimed.is_some()) + usize::from(b.claimed.is_some()),
        1
    );
    let key = a.claimed.or(b.claimed).unwrap();
    first
        .apply(
            "claim",
            StoreCommand::Settle {
                key: key.clone(),
                now_ms: now + 1,
                result: success(),
            },
        )
        .await
        .unwrap();
    let replay = second
        .apply(
            "claim",
            StoreCommand::Settle {
                key: key.clone(),
                now_ms: now + 1000,
                result: success(),
            },
        )
        .await
        .unwrap();
    assert!(!replay.changed);
    let mut conflict = success();
    conflict.output = Some(json!({"Node":{"Partial":{"value":8}}}));
    assert!(
        second
            .apply(
                "claim",
                StoreCommand::Settle {
                    key,
                    now_ms: now + 2,
                    result: conflict
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        second.get("claim").await.unwrap().activations[activation]
            .attempts
            .len(),
        1
    );
}

#[tokio::test]
async fn memory_and_sqlite_keep_valid_sibling_acceptance_independent_of_revision() {
    let dir = tempfile::tempdir().unwrap();
    let stores: Vec<Arc<dyn GraphStore>> = vec![
        Arc::new(MemoryStore::default()),
        Arc::new(
            SqliteStore::new(pool(&dir.path().join("graph.db")).await)
                .await
                .unwrap(),
        ),
    ];
    for store in stores {
        let mut record = GraphRuntime::new(graph())
            .prepare("siblings", Data(json!({})))
            .unwrap();
        let mut sibling = record.activations.values().next().unwrap().clone();
        sibling.id = "second".into();
        sibling.task["id"] = json!("second");
        record.frontier.push(sibling.id.clone());
        record.activations.insert(sibling.id.clone(), sibling);
        record.activation_count = 2;
        let now = record.created_ms;
        let ids = record.frontier.clone();
        store.create(record).await.unwrap();
        let a = claim(&*store, "siblings", &ids[0], now)
            .await
            .claimed
            .unwrap();
        let b = claim(&*store, "siblings", &ids[1], now)
            .await
            .claimed
            .unwrap();
        store
            .apply(
                "siblings",
                StoreCommand::Settle {
                    key: a,
                    now_ms: now + 1,
                    result: success(),
                },
            )
            .await
            .unwrap();
        store
            .apply(
                "siblings",
                StoreCommand::Settle {
                    key: b,
                    now_ms: now + 1,
                    result: success(),
                },
            )
            .await
            .unwrap();
        assert!(
            store
                .get("siblings")
                .await
                .unwrap()
                .activations
                .values()
                .all(|a| a.status == "accepted")
        );
    }
}

#[tokio::test]
async fn changing_a_graph_migration_checksum_is_refused_without_touching_host_history() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool(&dir.path().join("graph.db")).await;
    SqliteStore::new(pool.clone()).await.unwrap();
    sqlx::query("UPDATE gg_schema_migrations SET checksum='wrong'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(SqliteStore::new(pool).await.is_err());
}

#[tokio::test]
async fn a_claim_cannot_bypass_a_frozen_total_deadline() {
    let mut authoring = support::plan(&["work"], &[]);
    authoring.run_policy.timeout_ms = Some(0);
    let mut registry = support::registry("deadline@1");
    registry
        .register_handler("work", 1, |_, _| async {
            gewu_graph::NodeResult::Partial(json!({}))
        })
        .unwrap();
    let record = GraphRuntime::new(authoring.validate_and_bind(&registry).unwrap())
        .prepare("deadline", Data(json!({})))
        .unwrap();
    let activation = record.frontier[0].clone();
    let now = record.created_ms;
    let store = MemoryStore::default();
    store.create(record).await.unwrap();
    assert!(
        store
            .apply(
                "deadline",
                StoreCommand::Claim {
                    deadline_ms: None,
                    activation_id: activation,
                    now_ms: now + 1,
                    lease_until_ms: now + 10
                }
            )
            .await
            .is_err()
    );
    assert!(
        store
            .get("deadline")
            .await
            .unwrap()
            .activations
            .values()
            .all(|a| a.attempts.is_empty())
    );
}

#[tokio::test]
async fn advancement_cas_commits_only_one_successor_set_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    GraphRuntime::new(graph())
        .with_store(store.clone())
        .create("expand", Data(json!({})))
        .await
        .unwrap();
    let record = store.get("expand").await.unwrap();
    let now = record.created_ms;
    let key = claim(&*store, "expand", &record.frontier[0], now)
        .await
        .claimed
        .unwrap();
    store
        .apply(
            "expand",
            StoreCommand::Settle {
                key,
                now_ms: now + 1,
                result: success(),
            },
        )
        .await
        .unwrap();
    let accepted = store.get("expand").await.unwrap();
    let successor = |id: &str| {
        let mut next = record.activations.values().next().unwrap().clone();
        next.id = id.into();
        next.task["id"] = json!(id);
        next
    };
    let advance = |id: &str| StoreCommand::Advance {
        expected_revision: accepted.revision,
        checkpoint: json!({"committed":id}),
        next: vec![successor(id)],
        status: "running".into(),
        error: None,
        now_ms: now + 2,
    };
    assert!(store.apply("expand", advance("one")).await.unwrap().changed);
    let reopened = SqliteStore::new(pool(&path).await).await.unwrap();
    assert!(
        !reopened
            .apply("expand", advance("two"))
            .await
            .unwrap()
            .changed
    );
    let restored = reopened.get("expand").await.unwrap();
    assert_eq!(restored.frontier, ["one"]);
    assert_eq!(restored.checkpoint, json!({"committed":"one"}));
    assert!(!restored.activations.contains_key("two"));
}

#[tokio::test]
async fn stale_cleanup_cannot_release_a_replacement_cleanup_claim() {
    let store = MemoryStore::default();
    let record = GraphRuntime::new(graph())
        .prepare("cleanup", Data(json!({})))
        .unwrap();
    let activation = record.frontier[0].clone();
    let now = record.created_ms;
    store.create(record).await.unwrap();
    let key = claim(&store, "cleanup", &activation, now)
        .await
        .claimed
        .unwrap();
    store
        .apply(
            "cleanup",
            StoreCommand::RecoverExpired { now_ms: now + 100 },
        )
        .await
        .unwrap();
    let old = store
        .apply(
            "cleanup",
            StoreCommand::ClaimCleanup {
                key: key.clone(),
                now_ms: now + 100,
                lease_until_ms: now + 200,
            },
        )
        .await
        .unwrap()
        .cleanup_claim
        .unwrap();
    let new = store
        .apply(
            "cleanup",
            StoreCommand::ClaimCleanup {
                key,
                now_ms: now + 200,
                lease_until_ms: now + 300,
            },
        )
        .await
        .unwrap()
        .cleanup_claim
        .unwrap();
    assert!(
        store
            .apply(
                "cleanup",
                StoreCommand::FinishCleanup {
                    key: old,
                    now_ms: now + 201,
                    error: None,
                    retry: false
                }
            )
            .await
            .is_err()
    );
    store
        .apply(
            "cleanup",
            StoreCommand::FinishCleanup {
                key: new,
                now_ms: now + 201,
                error: None,
                retry: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.get("cleanup").await.unwrap().activations[&activation].status,
        "failed"
    );
}

#[tokio::test]
async fn invalid_initial_identity_or_manifest_never_leaves_partial_rows() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool(&dir.path().join("graph.db")).await;
    let store = SqliteStore::new(pool.clone()).await.unwrap();
    for tamper in ["identity", "manifest"] {
        let mut record = GraphRuntime::new(graph())
            .prepare(tamper, Data(json!({})))
            .unwrap();
        if tamper == "identity" {
            record.activations.values_mut().next().unwrap().id = "../escape".into();
        } else {
            record.manifest.as_mut().unwrap()["build"] = json!("changed");
        }
        assert!(store.create(record).await.is_err());
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM gg_instances")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn raw_dependency_mutation_cannot_bypass_atomic_subscription_creation() {
    let store = MemoryStore::default();
    let record = GraphRuntime::new(graph())
        .prepare("raw_dependency", Data(json!({})))
        .unwrap();
    let activation = record.frontier[0].clone();
    let now = record.created_ms;
    store.create(record).await.unwrap();
    assert!(
        store
            .apply(
                "raw_dependency",
                StoreCommand::BindExport {
                    activation_id: activation.clone(),
                    subscription_id: "not-created".into(),
                    now_ms: now
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        store.get("raw_dependency").await.unwrap().activations[&activation].status,
        "ready"
    );
}
