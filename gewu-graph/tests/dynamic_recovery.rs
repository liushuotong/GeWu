#![cfg(feature = "sqlite")]
mod support;

use gewu_graph::{
    GraphSend, NodeResult,
    runtime::{GraphRuntime, RuntimeOptions},
    store::{GraphStore, StoreCommand, child_instance_id, sqlite::SqliteStore},
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use support::{Data, plan, pool, registry};
use tokio::sync::Notify;

#[tokio::test]
async fn child_creation_replay_reuses_one_frozen_invocation_and_rejects_changed_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let runtime = GraphRuntime::new(support::graph()).with_store(store.clone());
    runtime.create("parent", Data(json!({}))).await.unwrap();
    let parent = store.get("parent").await.unwrap();
    let now = parent.created_ms;
    let key = store
        .apply(
            "parent",
            StoreCommand::Claim {
                activation_id: parent.frontier[0].clone(),
                deadline_ms: None,
                now_ms: now,
                lease_until_ms: now + 1000,
            },
        )
        .await
        .unwrap()
        .claimed
        .unwrap();
    let id = child_instance_id("parent", &key.activation_id, "nested").unwrap();
    let prepare = |input| runtime.prepare(&id, Data(input)).unwrap();
    let first = store
        .ensure_child(&key, "nested", prepare(json!({"input":1})), now + 1)
        .await
        .unwrap();
    let reopened = SqliteStore::new(pool(&path).await).await.unwrap();
    assert_eq!(
        reopened
            .ensure_child(&key, "nested", prepare(json!({"input":1})), now + 2)
            .await
            .unwrap(),
        first
    );
    assert!(
        reopened
            .ensure_child(&key, "nested", prepare(json!({"input":2})), now + 2)
            .await
            .is_err()
    );
    let parent = reopened.get("parent").await.unwrap();
    assert_eq!(
        parent.activations[&key.activation_id].status,
        "waiting_child"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM gg_invocations")
            .fetch_one(&pool(&path).await)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn nested_restart_reattaches_without_spending_another_parent_attempt_or_recalling_accepted_child_work()
 {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let (fast, slow) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = registry("nested@1");
    let calls = fast.clone();
    registry
        .register_handler("fast", 1, move |_, _| {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"fast":true}))
            }
        })
        .unwrap();
    let (calls, signal, gate) = (slow.clone(), entered.clone(), release.clone());
    registry
        .register_handler("slow", 1, move |_, ctx| {
            let (calls, signal, gate) = (calls.clone(), signal.clone(), gate.clone());
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if ctx.attempt == 1 {
                    signal.notify_one();
                    std::future::pending::<()>().await;
                }
                gate.notified().await;
                NodeResult::Partial(json!({"slow":true}))
            }
        })
        .unwrap();
    let mut child = plan(&["fast", "slow"], &[("fast", "slow")]);
    child.nodes[1].policy.max_attempts = 2;
    child.run_policy.capacities.insert("worker".into(), 1);
    let mut parent = plan(&["child"], &[]);
    parent.nodes[0].handler = None;
    parent.nodes[0].subgraph = Some(Box::new(child));
    parent.run_policy.capacities.insert("worker".into(), 1);
    let graph = parent.validate_and_bind(&registry).unwrap();
    let runtime = GraphRuntime::new(graph.clone())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            // This scenario drives lease expiry through the store below, so
            // the runtime lease only has to outlive one attempt's
            // bookkeeping. A durable store fsyncs every commit, and a 30ms
            // lease expired mid-attempt on a loaded CI runner: the child
            // failed before the parked handler ran and the test waited for
            // that handler forever.
            lease_ms: 2_000,
            ..Default::default()
        });
    runtime.create("nested", Data(json!({}))).await.unwrap();
    let mut task = tokio::spawn(async move { runtime.resume("nested").await });
    tokio::select! {
        started = tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified()) => {
            started.expect("the slow attempt did not start");
        }
        outcome = &mut task => panic!("resume ended before the slow attempt started: {outcome:?}"),
    }
    let parent = store.get("nested").await.unwrap();
    let activation = parent.activations.values().next().unwrap();
    let child_id = activation.child.as_ref().unwrap().child_instance_id.clone();
    assert_eq!(activation.status, "waiting_child");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let child = store.get(&child_id).await.unwrap();
    let expiry = child
        .activations
        .values()
        .find(|a| a.node == "slow")
        .unwrap()
        .attempts[0]
        .lease_until_ms;
    store
        .apply(&child_id, StoreCommand::RecoverExpired { now_ms: expiry })
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let runtime = GraphRuntime::new(graph).with_store(reopened.clone());
    release.notify_one();
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), runtime.resume("nested"))
        .await
        .expect("resume did not settle")
        .unwrap();
    assert_eq!(output.0, json!({"fast":true,"slow":true}));
    assert_eq!(fast.load(Ordering::SeqCst), 1);
    assert_eq!(slow.load(Ordering::SeqCst), 2);
    let parent = reopened.get("nested").await.unwrap();
    let activation = parent.activations.values().next().unwrap();
    assert_eq!(activation.attempts.len(), 1);
    assert_eq!(
        activation.child.as_ref().unwrap().child_instance_id,
        child_id
    );
    assert!(
        parent
            .events
            .iter()
            .any(|e| e.kind == "coordinator_resumed")
    );
}

#[tokio::test]
async fn repeated_send_targets_keep_ordinal_input_identity_and_are_not_expanded_again_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = registry("send@1");
    registry
        .register_handler("expand", 1, |_, _| async {
            NodeResult::Send(vec![
                GraphSend("item".into(), Data(json!({"n":1}))),
                GraphSend("item".into(), Data(json!({"n":2}))),
            ])
        })
        .unwrap();
    let observed = calls.clone();
    registry
        .register_handler("item", 1, move |state: Data, _| {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"n":state.0["n"]}))
            }
        })
        .unwrap();
    let graph = plan(&["expand", "item"], &[])
        .validate_and_bind(&registry)
        .unwrap();
    GraphRuntime::new(graph.clone())
        .with_store(store.clone())
        .run("send", Data(json!({})))
        .await
        .unwrap();
    let state = store.get("send").await.unwrap();
    let items: Vec<_> = state
        .activations
        .values()
        .filter(|a| a.node == "item")
        .collect();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0].id, items[1].id);
    assert!(
        items
            .iter()
            .all(|item| item.task["origin"]["parent_activation_id"].is_string())
    );
    assert_ne!(
        items[0].task["origin"]["input_sha256"],
        items[1].task["origin"]["input_sha256"]
    );
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    GraphRuntime::new(graph)
        .with_store(reopened)
        .resume("send")
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn repository_reservation_survives_parent_wait_and_is_inherited_without_reacquisition() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = registry("reservations@1");
    let (signal, gate, observed) = (entered.clone(), release.clone(), calls.clone());
    registry
        .register_handler("work", 1, move |_, _| {
            let (signal, gate, observed) = (signal.clone(), gate.clone(), observed.clone());
            async move {
                let ordinal = observed.fetch_add(1, Ordering::SeqCst);
                signal.notify_one();
                if ordinal == 0 {
                    gate.notified().await;
                }
                NodeResult::Partial(json!({"done":true}))
            }
        })
        .unwrap();
    let mut child = plan(&["work"], &[]);
    child.nodes[0].policy.resources = vec!["repo:test".into()];
    let mut parent = plan(&["triage"], &[]);
    parent.nodes[0].handler = None;
    parent.nodes[0].subgraph = Some(Box::new(child));
    parent.nodes[0].policy.reservations = vec!["repo:test".into()];
    let graph = parent.validate_and_bind(&registry).unwrap();
    let first = GraphRuntime::new(graph.clone()).with_store(store.clone());
    let second = GraphRuntime::new(graph).with_store(store.clone());
    first.create("first_scope", Data(json!({}))).await.unwrap();
    second
        .create("second_scope", Data(json!({})))
        .await
        .unwrap();
    let task = tokio::spawn(async move { first.resume("first_scope").await });
    tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified())
        .await
        .expect("the nested attempt did not start");
    let parent = store.get("first_scope").await.unwrap();
    let child_id = &parent
        .activations
        .values()
        .next()
        .unwrap()
        .child
        .as_ref()
        .unwrap()
        .child_instance_id;
    let child = store.get(child_id).await.unwrap();
    assert_eq!(child.reservations.get("repo:test"), Some(child_id));
    assert!(
        child
            .activations
            .values()
            .all(|a| !a.resources.contains_key("repo:test"))
    );
    let key = store.get("second_scope").await.unwrap().frontier[0].clone();
    let now = parent.created_ms;
    assert!(
        store
            .apply(
                "second_scope",
                StoreCommand::Claim {
                    deadline_ms: None,
                    activation_id: key,
                    now_ms: now + 1,
                    lease_until_ms: now + 1000
                }
            )
            .await
            .unwrap()
            .claimed
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(30), task)
        .await
        .expect("the first scope did not settle")
        .unwrap()
        .unwrap();
    second.resume("second_scope").await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn reservation_on_a_leaf_is_rejected_instead_of_becoming_an_attempt_mutex() {
    let mut registry = registry("leaf-reservation@1");
    registry
        .register_handler("work", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    let mut plan = plan(&["work"], &[]);
    plan.nodes[0].policy.reservations = vec!["repo:test".into()];
    assert!(plan.validate_and_bind(&registry).is_err());
}

#[tokio::test]
async fn persisted_scope_cancellation_survives_reopen_and_prevents_child_execution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let runtime = GraphRuntime::new(support::graph()).with_store(store.clone());
    runtime
        .create("cancel_scope", Data(json!({})))
        .await
        .unwrap();
    let record = store.get("cancel_scope").await.unwrap();
    let now = record.created_ms;
    let key = store
        .apply(
            "cancel_scope",
            StoreCommand::Claim {
                deadline_ms: None,
                activation_id: record.frontier[0].clone(),
                now_ms: now,
                lease_until_ms: now + 1000,
            },
        )
        .await
        .unwrap()
        .claimed
        .unwrap();
    let id = child_instance_id("cancel_scope", &key.activation_id, "subgraph").unwrap();
    let child = runtime.prepare(&id, Data(json!({}))).unwrap();
    store
        .ensure_child(&key, "subgraph", child, now + 1)
        .await
        .unwrap();
    store.cancel_scope("cancel_scope", now + 2).await.unwrap();
    let reopened = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    assert!(reopened.get("cancel_scope").await.unwrap().cancel_requested);
    assert!(reopened.get(&id).await.unwrap().cancel_requested);
    assert!(
        GraphRuntime::new(support::graph())
            .with_store(reopened.clone())
            .resume(&id)
            .await
            .is_err()
    );
    assert!(
        reopened
            .get(&id)
            .await
            .unwrap()
            .activations
            .values()
            .all(|a| a.attempts.is_empty())
    );
}

#[tokio::test]
async fn zero_item_send_finishes_without_creating_child_activations() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let mut registry = registry("empty-expansion@1");
    registry
        .register_handler("expand", 1, |_, _| async { NodeResult::Send(vec![]) })
        .unwrap();
    let graph = plan(&["expand"], &[]).validate_and_bind(&registry).unwrap();
    GraphRuntime::new(graph)
        .with_store(store.clone())
        .run("empty", Data(json!({})))
        .await
        .unwrap();
    let instance = store.get("empty").await.unwrap();
    assert_eq!(instance.status, "succeeded");
    assert_eq!(instance.activation_count, 1);
    assert!(instance.frontier.is_empty());
}
