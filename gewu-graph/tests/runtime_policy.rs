use gewu_graph::runtime::{AdmissionController, GraphRuntime, NodePolicy, RuntimeOptions};
use gewu_graph::store::{GraphStore, memory::MemoryStore};
use gewu_graph::{NodeError, NodeResult, State, StateGraph};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Count(u32);
impl State for Count {
    type Partial = Count;
    fn merge(&self, update: Self) -> Self {
        Self(self.0 + update.0)
    }
}

async fn wait_for_event(store: &MemoryStore, id: &str, kind: &str, node: &str) {
    let mut changes = store.subscribe();
    loop {
        if store
            .get(id)
            .await
            .unwrap()
            .events
            .iter()
            .any(|event| event.kind == kind && event.node == node)
        {
            return;
        }
        changes.changed().await.unwrap();
    }
}

#[tokio::test]
async fn retryable_failure_preserves_attempts_and_passes_bounded_feedback() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node_with_context("work", |_, ctx| async move {
        if ctx.attempt < 3 {
            NodeResult::Fail(NodeError::new("TEMPORARY", "retry", true))
        } else {
            assert_eq!(ctx.previous.unwrap().error.unwrap().code, "TEMPORARY");
            NodeResult::Partial(Count(7))
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 3,
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile()).with_store(store.clone());
    assert_eq!(runtime.run("retry", Count::default()).await.unwrap().0, 7);
    let instance = store.get("retry").await.unwrap();
    let attempts: Vec<_> = instance
        .activations
        .values()
        .flat_map(|a| &a.attempts)
        .collect();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].error.as_ref().unwrap().code, "TEMPORARY");
    assert!(attempts[2].output.is_some());
}

#[tokio::test]
async fn permanent_failure_is_not_retried_even_with_remaining_budget() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", move |_| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            NodeResult::Fail(NodeError::new("INVALID", "permanent", false))
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 5,
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    assert!(
        GraphRuntime::new(graph.compile())
            .run("permanent", Count::default())
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_completed_peer_is_saved_before_the_superstep_finishes() {
    let blocked = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("start", |_| async { NodeResult::Partial(Count(0)) });
    graph.add_node("score", |_| async { NodeResult::Partial(Count(3)) });
    let (gate, signal) = (blocked.clone(), entered.clone());
    graph.add_node("trace", move |_| {
        let (gate, signal) = (gate.clone(), signal.clone());
        async move {
            signal.notify_one();
            gate.notified().await;
            NodeResult::Partial(Count(4))
        }
    });
    graph.set_entry_point("start");
    graph.add_edge("start", "score");
    graph.add_edge("start", "trace");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile()).with_store(store.clone());
    let task = tokio::spawn(async move { runtime.run("peers", Count::default()).await });
    entered.notified().await;
    wait_for_event(&store, "peers", "accepted", "score").await;
    let instance = store.get("peers").await.unwrap();
    assert_eq!(instance.status, "running");
    assert!(
        instance
            .activations
            .values()
            .any(|a| a.node == "score" && a.status == "accepted")
    );
    blocked.notify_one();
    assert_eq!(task.await.unwrap().unwrap().0, 7);
}

#[tokio::test]
async fn cancellation_waits_for_cleanup_before_releasing_admission() {
    let started = Arc::new(Notify::new());
    let cleaned = Arc::new(Notify::new());
    let allow_cleanup = Arc::new(Notify::new());
    let mut graph = StateGraph::<Count>::new();
    let signal = started.clone();
    graph.add_node_with_context("work", move |_, ctx| {
        let signal = signal.clone();
        async move {
            signal.notify_one();
            ctx.cancel.cancelled().await;
            std::future::pending().await
        }
    });
    let (signal, gate) = (cleaned.clone(), allow_cleanup.clone());
    graph
        .set_node_cleanup("work", move |_| {
            let (signal, gate) = (signal.clone(), gate.clone());
            async move {
                signal.notify_one();
                gate.notified().await;
                Ok(())
            }
        })
        .unwrap();
    graph.set_entry_point("work");
    let options = RuntimeOptions {
        capacities: [("worker".into(), 1)].into(),
        ..Default::default()
    };
    let runtime = GraphRuntime::new(graph.compile()).with_options(options);
    let cancel = runtime.cancellation();
    let admission = runtime.admission();
    let task = tokio::spawn(async move { runtime.run("cancel", Count::default()).await });
    started.notified().await;
    cancel.cancel();
    cleaned.notified().await;
    assert_eq!(admission.in_use("worker"), 1);
    allow_cleanup.notify_one();
    assert!(task.await.unwrap().is_err());
    assert_eq!(admission.in_use("worker"), 0);
}

#[tokio::test(start_paused = true)]
async fn retry_backoff_releases_compute_capacity() {
    let waiting = Arc::new(Notify::new());
    let mut graph = StateGraph::<Count>::new();
    let signal = waiting.clone();
    graph.add_node_with_context("work", move |_, ctx| {
        let signal = signal.clone();
        async move {
            if ctx.attempt == 1 {
                signal.notify_one();
                NodeResult::Fail(NodeError::new("TEMP", "retry", true))
            } else {
                NodeResult::Partial(Count(1))
            }
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 2,
                backoff_ms: 1000,
                max_backoff_ms: 1000,
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            capacities: [("worker".into(), 1)].into(),
            ..Default::default()
        });
    let admission = runtime.admission();
    let task = tokio::spawn(async move { runtime.run("backoff", Count::default()).await });
    waiting.notified().await;
    wait_for_event(&store, "backoff", "retry_scheduled", "work").await;
    assert_eq!(admission.in_use("worker"), 0);
    tokio::time::advance(Duration::from_millis(1000)).await;
    assert_eq!(task.await.unwrap().unwrap().0, 1);
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_backoff_never_starts_another_attempt() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", |_| async {
        NodeResult::Fail(NodeError::new("TEMP", "retry", true))
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 2,
                backoff_ms: 60_000,
                max_backoff_ms: 60_000,
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile()).with_store(store.clone());
    let cancel = runtime.cancellation();
    runtime
        .create("cancel_backoff", Count::default())
        .await
        .unwrap();
    let task = tokio::spawn(async move { runtime.resume("cancel_backoff").await });
    wait_for_event(&store, "cancel_backoff", "retry_scheduled", "work").await;
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    assert_eq!(
        store
            .get("cancel_backoff")
            .await
            .unwrap()
            .activations
            .values()
            .next()
            .unwrap()
            .attempts
            .len(),
        1
    );
}

#[tokio::test]
async fn feedback_is_bounded_and_rejected_candidates_remain_in_the_attempt_record() {
    use gewu_graph::validation::OutputContract;
    let mut graph = StateGraph::<Count>::new();
    graph.add_node_with_context("work", |_, ctx| async move {
        if ctx.attempt == 1 {
            NodeResult::Fail(NodeError::new("é".repeat(2000), "x".repeat(20_000), true))
        } else {
            let previous = ctx.previous.unwrap().error.unwrap();
            assert!(previous.message.len() <= 4096);
            assert!(previous.code.len() <= 128);
            NodeResult::Partial(Count(2))
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 2,
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    assert_eq!(
        GraphRuntime::new(graph.compile())
            .run("bounded", Count::default())
            .await
            .unwrap()
            .0,
        2
    );
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", |_| async { NodeResult::Partial(Count(8)) });
    graph
        .set_output_contract(
            "work",
            OutputContract {
                schema: Some(serde_json::json!({"type":"string"})),
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    assert!(
        GraphRuntime::new(graph.compile())
            .with_store(store.clone())
            .run("candidate", Count::default())
            .await
            .is_err()
    );
    let instance = store.get("candidate").await.unwrap();
    assert!(
        instance.activations.values().next().unwrap().attempts[0]
            .candidate
            .is_some()
    );
}

#[tokio::test]
async fn nested_graph_errors_keep_their_public_error_type() {
    let mut child = StateGraph::<Count>::new();
    child.set_entry_point("missing");
    let mut parent = StateGraph::<Count>::new();
    parent.add_subgraph_node("child", child.compile());
    parent.set_entry_point("child");
    assert!(
        matches!(parent.compile().ainvoke(Count::default()).await,Err(gewu_graph::GraphError::NodeNotFound(name)) if name=="missing")
    );
}

#[tokio::test]
async fn distinct_request_deltas_are_not_deduplicated_by_request_id() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node_with_context("work", |_, ctx| async move {
        for (id, tokens) in [("one", 2), ("two", 3), ("two", 3)] {
            ctx.observe(
                id.into(),
                serde_json::json!({"request_id":"request","input_tokens":tokens}),
            )
            .await
            .unwrap();
        }
        NodeResult::Partial(Count(1))
    });
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    GraphRuntime::new(graph.compile())
        .with_store(store.clone())
        .run("usage", Count::default())
        .await
        .unwrap();
    let instance = store.get("usage").await.unwrap();
    let tokens: u64 = instance
        .events
        .iter()
        .filter(|event| event.kind == "observation")
        .map(|event| event.data["input_tokens"].as_u64().unwrap())
        .sum();
    assert_eq!(tokens, 5);
}

#[tokio::test]
async fn repeated_source_cursors_in_separate_attempts_keep_both_usage_deltas() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node_with_context("work", |_, ctx| async move {
        ctx.observe("seq-1".into(), serde_json::json!({"input_tokens":2}))
            .await
            .unwrap();
        if ctx.attempt == 1 {
            NodeResult::Fail(NodeError::new("TEMP", "retry", true))
        } else {
            NodeResult::Partial(Count(1))
        }
    });
    graph.set_entry_point("work");
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 2,
                ..Default::default()
            },
        )
        .unwrap();
    let store = Arc::new(MemoryStore::default());
    GraphRuntime::new(graph.compile())
        .with_store(store.clone())
        .run("retry_usage", Count::default())
        .await
        .unwrap();
    assert_eq!(
        store
            .get("retry_usage")
            .await
            .unwrap()
            .events
            .iter()
            .filter(|e| e.kind == "observation")
            .count(),
        2
    );
}

#[tokio::test]
async fn cleanup_failure_quarantines_capacity_and_prevents_retry() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", |_| async { NodeResult::Partial(Count(1)) });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 3,
                ..Default::default()
            },
        )
        .unwrap();
    graph
        .set_node_cleanup("work", |_| async {
            Err(NodeError::new(
                "PROCESS_ALIVE",
                "cannot confirm cleanup",
                true,
            ))
        })
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            capacities: [("worker".into(), 1)].into(),
            ..Default::default()
        });
    let admission = runtime.admission();
    assert!(runtime.run("quarantine", Count::default()).await.is_err());
    assert_eq!(admission.in_use("worker"), 1);
    let record = store.get("quarantine").await.unwrap();
    let activation = record.activations.values().next().unwrap();
    assert_eq!(activation.status, "cleanup_required");
    assert_eq!(activation.attempts.len(), 1);
    assert!(activation.attempts[0].output.is_none());
}

#[tokio::test(start_paused = true)]
async fn timeouts_exhaust_the_frozen_attempt_count() {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", move |_| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 2,
                attempt_timeout_ms: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    assert!(
        GraphRuntime::new(graph.compile())
            .with_store(store.clone())
            .run("timeout", Count::default())
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        store
            .get("timeout")
            .await
            .unwrap()
            .activations
            .values()
            .next()
            .unwrap()
            .attempts
            .len(),
        2
    );
}

#[tokio::test]
async fn a_nested_graph_does_not_hold_its_childs_only_worker_slot() {
    let mut child = StateGraph::<Count>::new();
    child.add_node("work", |_| async { NodeResult::Partial(Count(3)) });
    child.set_entry_point("work");
    let mut parent = StateGraph::<Count>::new();
    parent.add_subgraph_node("child", child.compile());
    parent.set_entry_point("child");
    let result = GraphRuntime::new(parent.compile())
        .with_options(RuntimeOptions {
            capacities: [("worker".into(), 1)].into(),
            ..Default::default()
        })
        .run("nested", Count::default())
        .await
        .unwrap();
    assert_eq!(result.0, 3);
}

#[tokio::test]
async fn shared_resource_keys_are_acquired_together_and_bound_parallel_sends() {
    let active = Arc::new(AtomicUsize::new(0));
    let max = Arc::new(AtomicUsize::new(0));
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("start", |_| async {
        NodeResult::Send(
            (0..20)
                .map(|index| {
                    gewu_graph::GraphSend(
                        if index % 2 == 0 { "left" } else { "right" }.into(),
                        Count::default(),
                    )
                })
                .collect(),
        )
    });
    for (name, keys) in [("left", ["a", "b"]), ("right", ["b", "a"])] {
        let (active, max) = (active.clone(), max.clone());
        graph.add_node(name, move |_| {
            let (active, max) = (active.clone(), max.clone());
            async move {
                let concurrent = active.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(concurrent, Ordering::SeqCst);
                tokio::task::yield_now().await;
                active.fetch_sub(1, Ordering::SeqCst);
                NodeResult::Partial(Count(1))
            }
        });
        graph
            .set_node_policy(
                name,
                NodePolicy {
                    resources: keys.into_iter().map(String::from).collect(),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    graph.set_entry_point("start");
    let output = GraphRuntime::new(graph.compile())
        .with_options(RuntimeOptions {
            capacities: [("worker".into(), 2)].into(),
            ..Default::default()
        })
        .run("resources", Count::default())
        .await
        .unwrap();
    assert_eq!(output.0, 20);
    assert_eq!(max.load(Ordering::SeqCst), 1);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn transient_retention_drops_old_inputs_without_resetting_activation_limits() {
    let mut graph = StateGraph::<Count>::new();
    for name in ["first", "second", "last"] {
        graph.add_node(name, |_| async { NodeResult::Partial(Count(1)) });
    }
    graph.set_entry_point("first");
    graph.add_edge("first", "second");
    graph.add_edge("second", "last");
    let store = Arc::new(MemoryStore::transient());
    let runtime = GraphRuntime::new(graph.compile()).with_store(store.clone());
    assert_eq!(
        runtime.run("transient", Count::default()).await.unwrap().0,
        3
    );
    assert!(store.get("transient").await.unwrap().activations.is_empty());
    let limited = GraphRuntime::new(graph.compile())
        .with_store(store.clone())
        .with_options(RuntimeOptions {
            max_activations: 2,
            ..Default::default()
        });
    assert!(limited.run("limited", Count::default()).await.is_err());
    assert_eq!(store.get("limited").await.unwrap().status, "failed");
}

#[tokio::test]
async fn cancelling_a_parent_waits_for_child_cleanup() {
    let started = Arc::new(Notify::new());
    let cleaned = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut child = StateGraph::<Count>::new();
    let signal = started.clone();
    child.add_node_with_context("work", move |_, ctx| {
        let signal = signal.clone();
        async move {
            signal.notify_one();
            ctx.cancel.cancelled().await;
            std::future::pending().await
        }
    });
    let (signal, gate) = (cleaned.clone(), release.clone());
    child
        .set_node_cleanup("work", move |_| {
            let (signal, gate) = (signal.clone(), gate.clone());
            async move {
                signal.notify_one();
                gate.notified().await;
                Ok(())
            }
        })
        .unwrap();
    child.set_entry_point("work");
    let mut parent = StateGraph::<Count>::new();
    parent.add_subgraph_node("child", child.compile());
    parent.set_entry_point("child");
    let runtime = GraphRuntime::new(parent.compile()).with_options(RuntimeOptions {
        capacities: [("worker".into(), 1)].into(),
        ..Default::default()
    });
    let (cancel, admission) = (runtime.cancellation(), runtime.admission());
    let mut task =
        tokio::spawn(async move { runtime.run("parent_cancel", Count::default()).await });
    started.notified().await;
    cancel.cancel();
    tokio::select! {biased; _=&mut task=>panic!("Parent returned before child cleanup"),_=cleaned.notified()=>{}}
    assert_eq!(admission.in_use("worker"), 1);
    release.notify_one();
    assert!(task.await.unwrap().is_err());
    assert_eq!(admission.in_use("worker"), 0);
}

#[tokio::test(start_paused = true)]
async fn losing_a_data_lease_does_not_skip_owned_resource_cleanup() {
    let started = Arc::new(Notify::new());
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let mut graph = StateGraph::<Count>::new();
    let signal = started.clone();
    graph.add_node_with_context("work", move |_, ctx| {
        let signal = signal.clone();
        async move {
            signal.notify_one();
            ctx.cancel.cancelled().await;
            std::future::pending().await
        }
    });
    let observed = cleanup_calls.clone();
    graph
        .set_node_cleanup("work", move |_| {
            let observed = observed.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(1)).await;
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .unwrap();
    graph.set_entry_point("work");
    let store = Arc::new(MemoryStore::default());
    let runtime = GraphRuntime::new(graph.compile()).with_store(store.clone());
    let cancel = runtime.cancellation();
    let task = tokio::spawn(async move { runtime.run("lease_cleanup", Count::default()).await });
    started.notified().await;
    store
        .apply(
            "lease_cleanup",
            gewu_graph::store::StoreCommand::RecoverExpired { now_ms: i64::MAX },
        )
        .await
        .unwrap();
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
    assert!(
        store
            .get("lease_cleanup")
            .await
            .unwrap()
            .activations
            .values()
            .all(|a| a.attempts.iter().all(|attempt| attempt.output.is_none()))
    );
}

#[tokio::test]
async fn transient_parent_drops_completed_child_checkpoints_after_consumption() {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut child = StateGraph::<Count>::new();
    child.add_node_with_context("work", move |_, ctx| {
        let sender = sender.clone();
        async move {
            sender.send(ctx.instance_id).unwrap();
            NodeResult::Partial(Count(3))
        }
    });
    child.set_entry_point("work");
    let mut parent = StateGraph::<Count>::new();
    parent.add_subgraph_node("child", child.compile());
    parent.set_entry_point("child");
    let store = Arc::new(MemoryStore::transient());
    assert_eq!(
        GraphRuntime::new(parent.compile())
            .with_store(store.clone())
            .run("transient_child", Count::default())
            .await
            .unwrap()
            .0,
        3
    );
    let child_id = receiver.recv().await.unwrap();
    assert!(store.get(&child_id).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn legacy_host_permits_and_graph_attempts_share_one_admission_budget() {
    let admission = Arc::new(gewu_graph::runtime::AdmissionController::new(
        std::collections::BTreeMap::from([("worker".into(), 1)]),
    ));
    let legacy = admission.try_acquire(vec!["worker".into()]).unwrap();
    assert!(admission.try_acquire(vec!["worker".into()]).is_none());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", move |_| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            NodeResult::Partial(Count(1))
        }
    });
    graph.set_entry_point("work");
    let runtime = GraphRuntime::new(graph.compile())
        .with_options(RuntimeOptions {
            capacities: std::collections::BTreeMap::from([("worker".into(), 1)]),
            ..Default::default()
        })
        .with_admission(admission.clone());
    let run = runtime.run("host-and-graph", Count::default());
    tokio::pin!(run);
    assert!(
        tokio::time::timeout(Duration::from_millis(10), run.as_mut())
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(legacy);
    assert_eq!(run.await.unwrap().0, 1);
    assert_eq!(admission.in_use("worker"), 0);
}

fn worker_graph(
    total_ms: u64,
    queue_ms: u64,
    sleep_ms: u64,
    started: Option<Arc<Notify>>,
) -> StateGraph<Count> {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("work", move |_| {
        let started = started.clone();
        async move {
            if let Some(started) = started {
                started.notify_one();
            }
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
            NodeResult::Partial(Count(1))
        }
    });
    graph
        .set_node_policy(
            "work",
            NodePolicy {
                max_attempts: 1,
                total_timeout_ms: Some(total_ms),
                queue_timeout_ms: Some(queue_ms),
                resources: vec!["worker".into()],
                ..Default::default()
            },
        )
        .unwrap();
    graph
}

async fn admitted_worker() -> (
    Arc<AdmissionController>,
    tokio::task::JoinHandle<()>,
    Arc<Notify>,
) {
    let admission = Arc::new(AdmissionController::new(std::collections::BTreeMap::from(
        [("worker".to_string(), 1)],
    )));
    let started = Arc::new(Notify::new());
    let mut graph = worker_graph(5_000, 5_000, 500, Some(started.clone()));
    graph.set_entry_point("work");
    let runtime = GraphRuntime::new(graph.compile())
        .with_store(Arc::new(MemoryStore::default()))
        .with_admission(admission.clone());
    let holder = tokio::spawn(async move {
        runtime.run("holder", Count::default()).await.unwrap();
    });
    started.notified().await;
    (admission, holder, started)
}

#[tokio::test]
async fn queued_work_does_not_spend_the_execution_budget() {
    let (admission, holder, _) = admitted_worker().await;
    let mut graph = worker_graph(100, 5_000, 10, None);
    graph.set_entry_point("work");
    let runtime = GraphRuntime::new(graph.compile())
        .with_store(Arc::new(MemoryStore::default()))
        .with_admission(admission);
    let queued = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.run("queued", Count::default()),
    )
    .await
    .expect("queued run must be released")
    .expect("waiting longer than the execution budget must not fail the node");
    assert_eq!(queued.0, 1);
    holder.await.unwrap();
}

#[tokio::test]
async fn a_permit_that_never_arrives_fails_at_the_queue_deadline() {
    let (admission, holder, _) = admitted_worker().await;
    let mut graph = worker_graph(5_000, 50, 10, None);
    graph.set_entry_point("work");
    let runtime = GraphRuntime::new(graph.compile())
        .with_store(Arc::new(MemoryStore::default()))
        .with_admission(admission);
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        runtime.run("never", Count::default()),
    )
    .await
    .expect("queue deadline must release the waiter")
    .unwrap_err()
    .to_string();
    assert!(error.contains("Queue time"), "{error}");
    holder.await.unwrap();
}

#[tokio::test]
async fn dependency_wait_does_not_spend_the_queue_budget() {
    let mut graph = StateGraph::<Count>::new();
    graph.add_node("slow", |_| async {
        tokio::time::sleep(Duration::from_millis(120)).await;
        NodeResult::Partial(Count(1))
    });
    graph.add_node("fast", |_| async { NodeResult::Partial(Count(1)) });
    graph.add_node("joined", |_| async { NodeResult::Partial(Count(1)) });
    graph
        .set_node_policy(
            "joined",
            NodePolicy {
                total_timeout_ms: Some(500),
                queue_timeout_ms: Some(50),
                ..Default::default()
            },
        )
        .unwrap();
    graph.set_entry_point("slow");
    graph.add_edge("slow", "fast");
    graph.add_waiting_edge(["fast", "slow"], "joined");
    let runtime = GraphRuntime::new(graph.compile()).with_store(Arc::new(MemoryStore::default()));
    let result = runtime
        .run("join", Count::default())
        .await
        .expect("dependency wait must not consume the admission budget");
    assert_eq!(result.0, 3);
}
