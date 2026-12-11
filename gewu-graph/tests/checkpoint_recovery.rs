#![cfg(feature = "sqlite")]
mod support;

use gewu_graph::{
    NodeResult,
    runtime::{GraphRuntime, NodePolicy, RuntimeOptions},
    store::{GraphStore, StoreCommand, sqlite::SqliteStore},
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use support::{Data, plan, pool, registry};
use tokio::sync::Notify;

struct RenewObserved {
    inner: Arc<SqliteStore>,
    renewed: Notify,
}
#[async_trait::async_trait]
impl GraphStore for RenewObserved {
    fn is_durable(&self) -> bool {
        true
    }
    fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.inner.subscribe()
    }
    async fn create(
        &self,
        record: gewu_graph::store::InstanceRecord,
    ) -> Result<(), gewu_graph::GraphError> {
        self.inner.create(record).await
    }
    async fn get(
        &self,
        id: &str,
    ) -> Result<gewu_graph::store::InstanceRecord, gewu_graph::GraphError> {
        self.inner.get(id).await
    }
    async fn apply(
        &self,
        id: &str,
        command: StoreCommand,
    ) -> Result<gewu_graph::store::StoreReply, gewu_graph::GraphError> {
        let renew = matches!(command, StoreCommand::Renew { .. });
        let reply = self.inner.apply(id, command).await?;
        if renew {
            self.renewed.notify_one();
        }
        Ok(reply)
    }
}

#[tokio::test]
async fn persisted_cancellation_interrupts_an_inflight_handler_without_waiting_for_lease_renewal() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(RenewObserved {
        inner: Arc::new(
            SqliteStore::new(pool(&dir.path().join("cancel-inflight.db")).await)
                .await
                .unwrap(),
        ),
        renewed: Notify::new(),
    });
    let entered = Arc::new(Notify::new());
    let cleaned = Arc::new(AtomicUsize::new(0));
    let mut bindings = registry("persisted-cancel@1");
    let signal = entered.clone();
    bindings
        .register_handler("work", 1, move |_, _| {
            let signal = signal.clone();
            async move {
                signal.notify_one();
                std::future::pending::<NodeResult<Data>>().await
            }
        })
        .unwrap();
    let calls = cleaned.clone();
    bindings
        .register_cleanup("owned", 1, move |context| {
            let calls = calls.clone();
            async move {
                assert!(context.cancel.is_cancelled());
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .unwrap();
    let mut authored = plan(&["work"], &[]);
    authored.nodes[0].cleanup =
        Some(serde_json::from_value(json!({"id":"owned","version":1})).unwrap());
    let runtime =
        GraphRuntime::new(authored.validate_and_bind(&bindings).unwrap()).with_store(store.clone());
    runtime
        .create("cancel-inflight", Data(json!({})))
        .await
        .unwrap();
    let now = store.get("cancel-inflight").await.unwrap().created_ms;
    let mut worker = tokio::spawn(async move { runtime.resume("cancel-inflight").await });
    entered.notified().await;
    store.renewed.notified().await;
    store.cancel_scope("cancel-inflight", now).await.unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), &mut worker).await;
    if outcome.is_err() {
        worker.abort();
    }
    assert!(
        outcome.is_ok(),
        "persisted cancellation was hidden behind a 30-second lease"
    );
    assert_eq!(cleaned.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_domain_transaction_can_commit_while_runtime_observations_wait_for_its_connection() {
    let dir = tempfile::tempdir().unwrap();
    let pool = pool(&dir.path().join("domain-transaction.db")).await;
    let store = Arc::new(SqliteStore::new(pool.clone()).await.unwrap());
    let mut registry = registry("domain-tx@1");
    registry
        .register_handler("domain", 1, move |_, ctx| {
            let pool = pool.clone();
            async move {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
                ctx.observe(
                    "domain-observation".into(),
                    json!({"kind":"usage","input_tokens":7}),
                )
                .await
                .unwrap();
                // The next query yields with the sole connection still held. A
                // blocked Observe/Renew must not stop polling us before commit.
                let value: i64 = sqlx::query_scalar("SELECT 7")
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                NodeResult::Partial(json!({"domain":value}))
            }
        })
        .unwrap();
    let graph = plan(&["domain"], &[]).validate_and_bind(&registry).unwrap();
    let runtime = GraphRuntime::new(graph).with_store(store.clone());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        runtime.run("domain-tx", Data(json!({}))),
    )
    .await;
    assert_eq!(
        result.expect("runtime starved its own handler").unwrap().0,
        json!({"domain":7})
    );
    assert!(
        store
            .get("domain-tx")
            .await
            .unwrap()
            .events
            .iter()
            .any(|event| event.data["input_tokens"] == 7)
    );
}

async fn accepted(store: &SqliteStore, id: &str, node: &str) {
    let mut changes = store.subscribe();
    loop {
        if store
            .get(id)
            .await
            .unwrap()
            .events
            .iter()
            .any(|e| e.kind == "accepted" && e.node == node)
        {
            return;
        }
        changes.changed().await.unwrap();
    }
}

#[tokio::test]
async fn reopening_keeps_accepted_score_and_retries_only_cleaned_interrupted_trace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let (scores, traces, sources, cleanups) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = registry("recovery@1");
    registry
        .register_handler("start", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    let calls = scores.clone();
    registry
        .register_handler("score", 1, move |_, _| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"score":false}))
            }
        })
        .unwrap();
    let (calls, signal, gate) = (traces.clone(), entered.clone(), release.clone());
    registry
        .register_handler("trace", 1, move |_, ctx| {
            let (calls, signal, gate) = (calls.clone(), signal.clone(), gate.clone());
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if ctx.attempt == 1 {
                    signal.notify_one();
                    std::future::pending::<()>().await;
                }
                assert_eq!(ctx.previous.unwrap().error.unwrap().code, "INTERRUPTED");
                gate.notified().await;
                NodeResult::Partial(json!({"trace":true}))
            }
        })
        .unwrap();
    let calls = cleanups.clone();
    registry
        .register_cleanup("owned", 1, move |ctx| {
            let calls = calls.clone();
            async move {
                assert!(!ctx.attempt_token.is_empty());
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .unwrap();
    let calls = sources.clone();
    registry
        .register_handler("source", 1, move |state: Data, _| {
            let calls = calls.clone();
            async move {
                assert_eq!(state.0, json!({"score":false,"trace":true}));
                calls.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"source":true}))
            }
        })
        .unwrap();
    let mut plan = plan(
        &["start", "score", "trace", "source"],
        &[("start", "score"), ("start", "trace")],
    );
    plan.nodes[2].policy = NodePolicy {
        max_attempts: 2,
        ..Default::default()
    };
    plan.nodes[2].cleanup =
        Some(serde_json::from_value(json!({"id":"owned","version":1})).unwrap());
    plan.joins =
        serde_json::from_value(json!([{"sources":["score","trace"],"target":"source"}])).unwrap();
    let graph = plan.validate_and_bind(&registry).unwrap();
    let runtime = GraphRuntime::new(graph.clone())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            workspace_root: Some(dir.path().join("attempts")),
            ..Default::default()
        });
    runtime.create("partial", Data(json!({}))).await.unwrap();
    let task = tokio::spawn(async move { runtime.resume("partial").await });
    entered.notified().await;
    accepted(&store, "partial", "score").await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let instance = store.get("partial").await.unwrap();
    let old = instance
        .activations
        .values()
        .find(|a| a.node == "trace")
        .unwrap()
        .attempts[0]
        .key
        .clone();
    let until = instance.activations[&old.activation_id].attempts[0].lease_until_ms;
    store
        .apply("partial", StoreCommand::RecoverExpired { now_ms: until })
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let retry = GraphRuntime::new(graph).with_store(reopened.clone());
    let task = tokio::spawn(async move { retry.resume("partial").await });
    // The second trace is held behind an explicit barrier; score cannot be recalled.
    let mut changes = reopened.subscribe();
    loop {
        let record = reopened.get("partial").await.unwrap();
        if record.activations[&old.activation_id].attempts.len() == 2 {
            break;
        }
        changes.changed().await.unwrap();
    }
    assert_eq!(scores.load(Ordering::SeqCst), 1);
    assert_eq!(sources.load(Ordering::SeqCst), 0);
    release.notify_one();
    let output = task.await.unwrap().unwrap();
    assert_eq!(output.0["source"], true);
    assert_eq!(traces.load(Ordering::SeqCst), 2);
    assert_eq!(cleanups.load(Ordering::SeqCst), 2);
    assert!(
        reopened
            .apply(
                "partial",
                StoreCommand::Observe {
                    key: old,
                    now_ms: until + 1,
                    id: "late".into(),
                    data: json!({})
                }
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn expired_resource_grant_blocks_other_instances_until_cleanup_is_confirmed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let mut registry = registry("resource@1");
    registry
        .register_handler("work", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    let mut plan = plan(&["work"], &[]);
    plan.run_policy.capacities.insert("worker".into(), 1);
    plan.nodes[0].policy.max_attempts = 2;
    let graph = plan.validate_and_bind(&registry).unwrap();
    let runtime = GraphRuntime::new(graph.clone()).with_store(store.clone());
    runtime.create("one", Data(json!({}))).await.unwrap();
    runtime.create("two", Data(json!({}))).await.unwrap();
    let one = store.get("one").await.unwrap();
    let two = store.get("two").await.unwrap();
    let now = one.created_ms.max(two.created_ms);
    let key = store
        .apply(
            "one",
            StoreCommand::Claim {
                activation_id: one.frontier[0].clone(),
                deadline_ms: None,
                now_ms: now,
                lease_until_ms: now + 10,
            },
        )
        .await
        .unwrap()
        .claimed
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    reopened
        .apply("one", StoreCommand::RecoverExpired { now_ms: now + 11 })
        .await
        .unwrap();
    let denied = reopened
        .apply(
            "two",
            StoreCommand::Claim {
                activation_id: two.frontier[0].clone(),
                deadline_ms: None,
                now_ms: now + 11,
                lease_until_ms: now + 100,
            },
        )
        .await
        .unwrap();
    assert!(
        denied.claimed.is_none(),
        "Lease expiry is not proof that resources stopped"
    );
    assert!(
        reopened
            .apply(
                "one",
                StoreCommand::Renew {
                    key: key.clone(),
                    now_ms: now + 11,
                    lease_until_ms: now + 100
                }
            )
            .await
            .is_err()
    );
    let cleanup = reopened
        .apply(
            "one",
            StoreCommand::ClaimCleanup {
                key: key.clone(),
                now_ms: now + 11,
                lease_until_ms: now + 100,
            },
        )
        .await
        .unwrap()
        .cleanup_claim
        .unwrap();
    reopened
        .apply(
            "one",
            StoreCommand::FinishCleanup {
                key: cleanup,
                now_ms: now + 12,
                error: None,
                retry: true,
            },
        )
        .await
        .unwrap();
    assert!(
        reopened
            .apply(
                "two",
                StoreCommand::Claim {
                    activation_id: two.frontier[0].clone(),
                    deadline_ms: None,
                    now_ms: now + 12,
                    lease_until_ms: now + 100
                }
            )
            .await
            .unwrap()
            .claimed
            .is_some()
    );
    assert_eq!(
        reopened.get("one").await.unwrap().activations[&key.activation_id].attempts[0].status,
        "interrupted"
    );
}

#[tokio::test]
async fn restore_rejects_changed_build_before_any_handler_and_keeps_frozen_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let mut plan = plan(&["work"], &[]);
    plan.run_policy.timeout_ms = Some(0);
    for (build, id) in [("original", "deadline"), ("changed", "unused")] {
        let mut registry = registry(build);
        let observed = calls.clone();
        registry
            .register_handler("work", 1, move |_, _| {
                let observed = observed.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    NodeResult::Partial(json!({}))
                }
            })
            .unwrap();
        let runtime =
            GraphRuntime::new(plan.validate_and_bind(&registry).unwrap()).with_store(store.clone());
        if id == "deadline" {
            runtime.create(id, Data(json!({}))).await.unwrap();
        } else {
            assert!(
                runtime
                    .resume("deadline")
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("mismatch")
            );
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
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
async fn restarting_cannot_extend_a_host_deadline_that_was_frozen_at_submission() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let mut registry = registry("host-deadline@1");
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    registry
        .register_handler("work", 1, move |_, _| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({}))
            }
        })
        .unwrap();
    let graph = plan(&["work"], &[]).validate_and_bind(&registry).unwrap();
    GraphRuntime::new(graph.clone())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            timeout_ms: Some(0),
            ..Default::default()
        })
        .create("host_deadline", Data(json!({})))
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    assert!(
        GraphRuntime::new(graph)
            .with_store(reopened)
            .with_options(RuntimeOptions {
                timeout_ms: Some(60_000),
                ..Default::default()
            })
            .resume("host_deadline")
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        store
            .get("host_deadline")
            .await
            .unwrap()
            .activations
            .values()
            .all(|a| a.attempts.is_empty())
    );
}

#[tokio::test]
async fn losing_a_cleanup_claim_does_not_abort_owned_resource_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let done = Arc::new(AtomicUsize::new(0));
    let mut registry = registry("cleanup-fence@1");
    registry
        .register_handler("work", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    let (signal, gate, calls) = (entered.clone(), release.clone(), done.clone());
    registry
        .register_cleanup("owned", 1, move |_| {
            let (signal, gate, calls) = (signal.clone(), gate.clone(), calls.clone());
            async move {
                signal.notify_one();
                gate.notified().await;
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .unwrap();
    let mut plan = plan(&["work"], &[]);
    plan.nodes[0].cleanup =
        Some(serde_json::from_value(json!({"id":"owned","version":1})).unwrap());
    let runtime = GraphRuntime::new(plan.validate_and_bind(&registry).unwrap())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            lease_ms: 30,
            ..Default::default()
        });
    runtime
        .create("cleanup_loss", Data(json!({})))
        .await
        .unwrap();
    let record = store.get("cleanup_loss").await.unwrap();
    let now = record.created_ms;
    let key = store
        .apply(
            "cleanup_loss",
            StoreCommand::Claim {
                activation_id: record.frontier[0].clone(),
                deadline_ms: None,
                now_ms: now,
                lease_until_ms: now + 1,
            },
        )
        .await
        .unwrap()
        .claimed
        .unwrap();
    store
        .apply(
            "cleanup_loss",
            StoreCommand::RecoverExpired { now_ms: now + 1 },
        )
        .await
        .unwrap();
    let task = tokio::spawn(async move { runtime.resume("cleanup_loss").await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified())
        .await
        .expect("the cleanup handler did not start");
    let record = store.get("cleanup_loss").await.unwrap();
    let expiry = record.activations[&key.activation_id].attempts[0]
        .cleanup
        .as_ref()
        .unwrap()
        .lease_until_ms;
    assert!(
        store
            .apply(
                "cleanup_loss",
                StoreCommand::ClaimCleanup {
                    key,
                    now_ms: expiry + 10_000,
                    lease_until_ms: expiry + 60_000
                }
            )
            .await
            .unwrap()
            .cleanup_claim
            .is_some()
    );
    // Wait for a rejected heartbeat while cleanup remains blocked, then permit cleanup.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    release.notify_one();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), task)
        .await
        .expect("the lost cleanup claim did not settle");
    assert!(outcome.unwrap().is_err());
    assert_eq!(done.load(Ordering::SeqCst), 1);
}
