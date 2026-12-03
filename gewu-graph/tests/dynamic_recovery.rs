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
async fn declarative_child_exports_wake_a_sibling_consumer_before_engineering_failure() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("sibling-export.db")).await)
            .await
            .unwrap(),
    );
    let consumed = Arc::new(Notify::new());
    let mut bindings = registry("sibling-exports@1");
    bindings
        .register_handler("start", 1, |_, _| async { NodeResult::Partial(json!({})) })
        .unwrap();
    bindings
        .register_handler("score", 1, |_, _| async {
            NodeResult::Partial(json!({"score":12}))
        })
        .unwrap();
    let gate = consumed.clone();
    bindings
        .register_handler("engineering", 1, move |_, _| {
            let gate = gate.clone();
            async move {
                gate.notified().await;
                NodeResult::Fail(gewu_graph::NodeError::new(
                    "ENGINEERING_FAILED",
                    "fixture",
                    false,
                ))
            }
        })
        .unwrap();
    let signal = consumed.clone();
    bindings
        .register_handler("compare", 1, move |_, ctx| {
            let signal = signal.clone();
            async move {
                assert_eq!(ctx.exports["score"].value.as_ref().unwrap()["output"], 12);
                signal.notify_one();
                NodeResult::Partial(json!({"comparison":12}))
            }
        })
        .unwrap();
    let child = json!({"schema_version":1,"id":"producer","revision":1,"state_schema":{"id":"data","version":1},"entry":"score","nodes":[{"id":"score","handler":{"id":"score","version":1}},{"id":"engineering","handler":{"id":"engineering","version":1}}],"edges":[["score","engineering"]],"exports":{"score":{"node":"score","pointer":"/score"}}});
    let root: gewu_graph::graph::plan::GraphPlan = serde_json::from_value(json!({"schema_version":1,"id":"root","revision":1,"state_schema":{"id":"data","version":1},"entry":"start","nodes":[{"id":"start","handler":{"id":"start","version":1}},{"id":"trial","subgraph":child},{"id":"compare","handler":{"id":"compare","version":1},"dependencies":[{"slot":"score","source":"trial","port":"score","mode":"settled"}]}],"edges":[["start","trial"],["start","compare"]]})).unwrap();
    let runtime =
        GraphRuntime::new(root.validate_and_bind(&bindings).unwrap()).with_store(store.clone());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.run("sibling-exports", Data(json!({}))),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    let record = store.get("sibling-exports").await.unwrap();
    assert_eq!(
        record
            .activations
            .values()
            .find(|a| a.node == "compare")
            .unwrap()
            .status,
        "accepted"
    );
}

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
            lease_ms: 30,
            ..Default::default()
        });
    runtime.create("nested", Data(json!({}))).await.unwrap();
    let task = tokio::spawn(async move { runtime.resume("nested").await });
    entered.notified().await;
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
    let output = runtime.resume("nested").await.unwrap();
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
    entered.notified().await;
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
    task.await.unwrap().unwrap();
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
async fn accepted_export_wakes_a_consumer_before_unrelated_child_work_finishes_and_survives_its_failure()
 {
    use gewu_graph::store::exports::{ExportMode, ExportRequest};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    let store = Arc::new(SqliteStore::new(pool(&path).await).await.unwrap());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut registry = registry("exports@1");
    registry
        .register_handler("score", 1, |_, _| async {
            NodeResult::Partial(json!({"score":false}))
        })
        .unwrap();
    let (signal, gate) = (entered.clone(), release.clone());
    registry
        .register_handler("engineering", 1, move |_, _| {
            let (signal, gate) = (signal.clone(), gate.clone());
            async move {
                signal.notify_one();
                gate.notified().await;
                NodeResult::Fail(gewu_graph::NodeError::new(
                    "ENGINEERING_FAILED",
                    "fixture",
                    false,
                ))
            }
        })
        .unwrap();
    let mut producer = plan(&["score", "engineering"], &[("score", "engineering")]);
    producer.exports = serde_json::from_value(
        json!({"score":{"node":"score","pointer":"/score","schema":{"type":"boolean"}}}),
    )
    .unwrap();
    let graph = producer.validate_and_bind(&registry).unwrap();
    let runtime = GraphRuntime::new(graph).with_store(store.clone());
    runtime.create("producer", Data(json!({}))).await.unwrap();
    let consumed = Arc::new(AtomicUsize::new(0));
    let calls = consumed.clone();
    let mut consumers = support::registry("consumer@1");
    consumers
        .register_handler("consume", 1, move |_, ctx| {
            let calls = calls.clone();
            async move {
                assert_eq!(ctx.exports["score"].value, Some(json!(false)));
                calls.fetch_add(1, Ordering::SeqCst);
                NodeResult::Partial(json!({"consumed":true}))
            }
        })
        .unwrap();
    let consumer_graph = plan(&["consume"], &[])
        .validate_and_bind(&consumers)
        .unwrap();
    let consumer = GraphRuntime::new(consumer_graph).with_store(store.clone());
    consumer.create("consumer", Data(json!({}))).await.unwrap();
    let activation = store.get("consumer").await.unwrap().frontier[0].clone();
    let request = ExportRequest {
        consumer_instance_id: "consumer".into(),
        consumer_activation_id: activation,
        slot: "score".into(),
        source_instance_id: "producer".into(),
        port: "score".into(),
        source_activation_id: None,
        mode: ExportMode::Accepted,
    };
    let subscription = store.subscribe_export(request.clone()).await.unwrap();
    assert_eq!(subscription.status, "pending");
    let consumer_task = tokio::spawn(async move { consumer.resume("consumer").await });
    let producer_task = tokio::spawn(async move { runtime.resume("producer").await });
    entered.notified().await;
    assert_eq!(
        consumer_task.await.unwrap().unwrap().0,
        json!({"consumed":true})
    );
    assert_eq!(consumed.load(Ordering::SeqCst), 1);
    assert_eq!(store.get("producer").await.unwrap().status, "running");
    release.notify_one();
    assert!(producer_task.await.unwrap().is_err());
    let reopened = SqliteStore::new(pool(&path).await).await.unwrap();
    let replay = reopened.subscribe_export(request).await.unwrap();
    assert_eq!(replay.id, subscription.id);
    assert_eq!(replay.value, Some(json!(false)));
    assert_eq!(replay.status, "ready");
    let mut corrupt = replay;
    corrupt.value = Some(json!(true));
    assert!(corrupt.verify().is_err());
}

#[tokio::test]
async fn settled_export_delivers_failure_but_accepted_dependency_never_fabricates_a_score() {
    use gewu_graph::store::exports::{ExportMode, ExportRequest};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(
        SqliteStore::new(pool(&dir.path().join("graph.db")).await)
            .await
            .unwrap(),
    );
    let mut registry = registry("failed-export@1");
    registry
        .register_handler("score", 1, |_, _| async {
            NodeResult::Fail(gewu_graph::NodeError::new(
                "SCORER_FAILED",
                "fixture",
                false,
            ))
        })
        .unwrap();
    let mut source = plan(&["score"], &[]);
    source.exports = serde_json::from_value(
        json!({"score":{"node":"score","pointer":"/score","schema":{"type":"boolean"}}}),
    )
    .unwrap();
    assert!(
        GraphRuntime::new(source.validate_and_bind(&registry).unwrap())
            .with_store(store.clone())
            .run("failed_source", Data(json!({})))
            .await
            .is_err()
    );
    let consumer = GraphRuntime::new(support::graph()).with_store(store.clone());
    for (id, mode) in [
        ("accepted", ExportMode::Accepted),
        ("settled", ExportMode::Settled),
    ] {
        consumer.create(id, Data(json!({}))).await.unwrap();
        let activation = store.get(id).await.unwrap().frontier[0].clone();
        let subscription = store
            .subscribe_export(ExportRequest {
                consumer_instance_id: id.into(),
                consumer_activation_id: activation.clone(),
                slot: "score".into(),
                source_instance_id: "failed_source".into(),
                port: "score".into(),
                source_activation_id: None,
                mode,
            })
            .await
            .unwrap();
        if id == "accepted" {
            assert_eq!(subscription.status, "blocked");
            assert!(subscription.value.is_none());
            assert_eq!(
                store.get(id).await.unwrap().activations[&activation].status,
                "failed"
            );
        } else {
            assert_eq!(subscription.status, "ready");
            let value = subscription.value.unwrap();
            assert_eq!(value["status"], "failed");
            assert!(value["output"].is_null());
            assert_eq!(value["error"]["code"], "SCORER_FAILED");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_for_an_export_consumes_the_total_node_budget_without_starting_an_attempt() {
    use gewu_graph::store::{
        exports::{ExportMode, ExportRequest},
        memory::MemoryStore,
    };
    let store = Arc::new(MemoryStore::default());
    let mut registry = registry("export-timeout@1");
    registry
        .register_handler("work", 1, |_, _| async {
            NodeResult::Partial(json!({"score":false}))
        })
        .unwrap();
    let mut source = plan(&["work"], &[]);
    source.exports =
        serde_json::from_value(json!({"score":{"node":"work","pointer":"/score"}})).unwrap();
    GraphRuntime::new(source.validate_and_bind(&registry).unwrap())
        .with_store(store.clone())
        .create("never_started", Data(json!({})))
        .await
        .unwrap();
    let mut consumer = plan(&["work"], &[]);
    consumer.nodes[0].policy.total_timeout_ms = Some(0);
    let runtime =
        GraphRuntime::new(consumer.validate_and_bind(&registry).unwrap()).with_store(store.clone());
    runtime
        .create("wait_budget", Data(json!({})))
        .await
        .unwrap();
    let activation = store.get("wait_budget").await.unwrap().frontier[0].clone();
    store
        .subscribe_export(ExportRequest {
            consumer_instance_id: "wait_budget".into(),
            consumer_activation_id: activation,
            slot: "score".into(),
            source_instance_id: "never_started".into(),
            port: "score".into(),
            source_activation_id: None,
            mode: ExportMode::Accepted,
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            runtime.resume("wait_budget")
        )
        .await
        .expect("Total node deadline must also bound export waits")
        .is_err()
    );
    assert!(
        store
            .get("wait_budget")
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
