//! Runs an interactive workflow through the shared graph lifecycle.

use crate::task::AgentFactory;
use crate::workflow::graph_state::NodeOutcome;
use crate::workflow::runtime_adapter::{self, RuntimeState};
use crate::workflow::spec::WorkflowSpec;
use gewu_graph::{
    GraphError,
    runtime::{GraphRuntime, InvocationContext},
    store::memory::MemoryStore,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Terminal status of a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    #[default]
    Running,
    Completed,
    Canceled,
    TimedOut,
    /// The graph itself failed (e.g. the superstep limit was hit); the
    /// message is in `RunState::error` and completed nodes keep their
    /// results.
    Failed,
}

impl RunStatus {
    /// Short human-readable label used in tool output and progress payloads.
    pub fn label(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Canceled => "canceled",
            RunStatus::TimedOut => "timed out",
            RunStatus::Failed => "failed",
        }
    }
}

/// Live state of a run, shared between the engine and the manager.
#[derive(Debug, Clone, Default)]
pub struct RunState {
    /// Nodes currently executing, in spec order.
    pub active_nodes: std::collections::BTreeSet<String>,
    pub status: RunStatus,
    /// Node currently executing (or the last one started).
    pub current_node: Option<String>,
    /// Declared node ids in spec order; `nodes` is keyed by id for lookups.
    pub order: Vec<String>,
    /// Completed nodes' outcomes, keyed by node id.
    pub nodes: BTreeMap<String, NodeOutcome>,
    pub tasks_done: usize,
    pub tasks_failed: usize,
    /// Agent calls attempted, counting reviewer calls and redos.
    pub tasks_attempted: usize,
    /// Why the graph failed, when `status` is `Failed`.
    pub error: Option<String>,
}

impl RunState {
    /// The last completed node's outputs, newline-joined.
    pub fn final_output(&self) -> String {
        self.order
            .iter()
            .rev()
            .find_map(|id| self.nodes.get(id))
            .map(|outcome| outcome.outputs.join("\n\n"))
            .unwrap_or_default()
    }
}

/// Runs the spec to completion, including owned cleanup on cancel/timeout.
pub async fn run(
    spec: WorkflowSpec,
    factory: Arc<dyn AgentFactory>,
    parent_session: String,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<RunState>>,
) {
    run_in(spec, factory, parent_session, None, cancel, state).await;
}

pub async fn run_in(
    spec: WorkflowSpec,
    factory: Arc<dyn AgentFactory>,
    parent_session: String,
    working_directory: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<RunState>>,
) {
    {
        let mut guard = state.lock().expect("run state mutex poisoned");
        guard.order = spec.nodes.iter().map(|node| node.id.clone()).collect();
    }
    if spec.timeout_secs() == 0 {
        state.lock().expect("run state mutex poisoned").status = RunStatus::TimedOut;
        return;
    }

    let mut adapter = None;
    let outcome = async {
        let build = runtime_adapter::executable_identity()
            .await
            .map_err(GraphError::ExecutionError)?;
        adapter = Some(runtime_adapter::compile(
            &spec,
            factory,
            state.clone(),
            build,
        )?);
        let runtime = GraphRuntime::new(adapter.as_ref().unwrap().graph.clone())
            .with_store(Arc::new(MemoryStore::transient()))
            .with_invocation(InvocationContext {
                session_id: Some(parent_session),
                working_directory,
                ..Default::default()
            });
        let id = uuid::Uuid::new_v4().to_string();
        let work = runtime.run(&id, RuntimeState::default());
        tokio::pin!(work);
        let stopped = async {
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! { biased;
            _ = stopped => { runtime.cancellation().cancel(); work.await },
            result = &mut work => result,
        }
    }
    .await;
    let mut state = state.lock().expect("run state mutex poisoned");
    state.status = match outcome {
        Ok(_) if cancel.load(Ordering::SeqCst) => RunStatus::Canceled,
        Ok(_) => RunStatus::Completed,
        Err(GraphError::NodeFailed { code, .. }) if code == "TIMEOUT" => RunStatus::TimedOut,
        Err(GraphError::NodeFailed { code, .. }) if code == "CANCELLED" => RunStatus::Canceled,
        Err(error) => {
            state.error = Some(error.to_string());
            RunStatus::Failed
        }
    };
    if state.status == RunStatus::Canceled
        && let Some(adapter) = adapter
    {
        adapter.publish_cancelled(&mut state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::engine;
    use crate::workflow::testutil::{ERROR_MARKER, ScriptedFactory};
    use serde_json::json;
    use std::time::{Duration, Instant};

    /// Runs `spec` to completion on a zero-delay factory and returns the
    /// shared run state.
    async fn run_spec(spec: serde_json::Value, factory: &Arc<ScriptedFactory>) -> RunState {
        let spec: WorkflowSpec = serde_json::from_value(spec).expect("spec should parse");
        let state = Arc::new(Mutex::new(RunState::default()));
        engine::run(
            spec,
            factory.clone(),
            "parent".to_string(),
            Arc::new(AtomicBool::new(false)),
            state.clone(),
        )
        .await;
        let guard = state.lock().unwrap();
        guard.clone()
    }

    #[tokio::test]
    async fn absent_edges_chain_nodes_in_order() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["first finding"]);
        factory.script("general", &["combined"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "read", "agent": "build", "for_each": ["a", "b"], "prompt": "read {{item}}"},
                    {"id": "combine", "agent": "general",
                     "prompt": "combine {{nodes.read.outputs}}"}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_done, 3);
        assert_eq!(
            state.nodes["read"].outputs,
            vec!["first finding", "first finding"]
        );
        assert_eq!(state.nodes["combine"].outputs, vec!["combined"]);
        assert_eq!(state.final_output(), "combined");

        let calls = factory.calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|call| call.parent_session == "parent"));
    }

    #[tokio::test]
    async fn from_node_uses_earlier_outputs_as_items() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["out-1", "out-2", "check-1", "check-2"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "produce", "agent": "build", "for_each": ["x", "y"], "prompt": "p"},
                    {"id": "verify", "agent": "build", "for_each": {"from": "produce"},
                     "prompt": "verify {{item}} #{{index}}"}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["produce"].outputs, vec!["out-1", "out-2"]);
        // One task per output of the producing node, in output order.
        assert_eq!(state.nodes["verify"].outputs, vec!["check-1", "check-2"]);
    }

    #[tokio::test]
    async fn explicit_edges_replace_the_chain() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["a-out", "c-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "a", "agent": "build", "prompt": "p"},
                    {"id": "b", "agent": "build", "prompt": "p"},
                    {"id": "c", "agent": "build", "prompt": "p"}
                ],
                "edges": [["a", "c"]]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        // a -> c directly; b is unreachable and stays skipped.
        assert_eq!(state.nodes["a"].outputs, vec!["a-out"]);
        assert_eq!(state.nodes["c"].outputs, vec!["c-out"]);
        assert!(!state.nodes.contains_key("b"));
        assert_eq!(state.order, vec!["a", "b", "c"]);
    }

    #[tokio::test]
    async fn a_join_waits_for_all_of_its_sources() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["split-out", "merged"]);
        factory.script("explore", &["left-out"]);
        factory.script("general", &["right-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "split", "agent": "build", "prompt": "p"},
                    {"id": "left", "agent": "explore", "prompt": "p"},
                    {"id": "right", "agent": "general", "prompt": "p"},
                    {"id": "merge", "agent": "build",
                     "prompt": "L={{nodes.left.outputs}} R={{nodes.right.outputs}}"}
                ],
                "edges": [["split", "left"], ["split", "right"], ["left", "merge"], ["right", "merge"]]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        // merge's prompt references both branches: rendering succeeded
        // only because both outcomes existed when it ran, and the call
        // count shows it ran exactly once (the join barrier held).
        assert_eq!(state.nodes["merge"].outputs, vec!["merged"]);
        assert_eq!(factory.calls.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn conditional_routing_retries_until_ok() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &[&format!("{ERROR_MARKER}boom"), "fine"]);
        factory.script("general", &["done-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "work", "agent": "build", "prompt": "p"},
                    {"id": "done", "agent": "general", "prompt": "p"}
                ],
                "conditional_edges": {"work": {"path": "{{nodes.work.status}}",
                    "map": {"failed": "work", "ok": "done"}}}
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["work"].outputs, vec!["fine"]);
        // The re-execution overwrote work's outcome; the run counters
        // still account for the failed first pass.
        assert_eq!(state.nodes["done"].outputs, vec!["done-out"]);
        assert_eq!(state.tasks_done, 2);
        assert_eq!(state.tasks_failed, 1);
    }

    #[tokio::test]
    async fn an_unmapped_route_ends_the_run() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &[&format!("{ERROR_MARKER}boom"), "fine"]);
        factory.script("general", &["done-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "work", "agent": "build", "prompt": "p"},
                    {"id": "done", "agent": "general", "prompt": "p"}
                ],
                // Only failures loop back; a passing run ends the graph.
                "conditional_edges": {"work": {"path": "{{nodes.work.status}}",
                    "map": {"failed": "work"}}}
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["work"].outputs, vec!["fine"]);
        assert!(!state.nodes.contains_key("done"));
        assert!(factory.calls.lock().unwrap().len() == 2);
    }

    #[tokio::test]
    async fn the_star_key_catches_every_other_value() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &[&format!("{ERROR_MARKER}boom"), "fine"]);
        factory.script("general", &["done-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "work", "agent": "build", "prompt": "p"},
                    {"id": "done", "agent": "general", "prompt": "p"}
                ],
                "conditional_edges": {"work": {"path": "{{nodes.work.failed_count}}",
                    "map": {"0": "done", "*": "work"}}}
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["work"].outputs, vec!["fine"]);
        assert_eq!(state.nodes["done"].outputs, vec!["done-out"]);
    }

    #[tokio::test]
    async fn routing_replaces_a_routers_plain_edges() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["work-out"]);
        factory.script("general", &["done-out"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "work", "agent": "build", "prompt": "p"},
                    {"id": "side", "agent": "build", "prompt": "p"},
                    {"id": "done", "agent": "general", "prompt": "p"}
                ],
                // Auto-chain would give work -> side; the router wins.
                "conditional_edges": {"work": {"path": "{{nodes.work.status}}",
                    "map": {"ok": "done"}}}
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert!(!state.nodes.contains_key("side"));
        assert_eq!(state.nodes["done"].outputs, vec!["done-out"]);
    }

    #[tokio::test]
    async fn concurrency_bound_holds() {
        let factory = Arc::new(ScriptedFactory::new(Duration::from_millis(100)));
        let state = run_spec(
            json!({
                "max_concurrency": 2,
                "nodes": [
                    {"id": "wide", "agent": "build", "for_each": [1, 2, 3, 4, 5, 6], "prompt": "p"}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(factory.peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn inline_agent_overrides_reach_the_factory() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));

        let state = run_spec(
            json!({
                "agents": {
                    "specialist": {
                        "base": "build",
                        "instructions": "Be terse.",
                        "tools": ["read_file", "grep"]
                    }
                },
                "nodes": [{"id": "work", "agent": "specialist", "prompt": "p"}]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        let calls = factory.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].base, "build");
        assert_eq!(calls[0].instructions.as_deref(), Some("Be terse."));
        assert_eq!(
            calls[0].tools,
            Some(vec!["read_file".to_string(), "grep".to_string()])
        );
    }

    #[tokio::test]
    async fn create_and_stream_failures_become_task_failures() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.fail_create("build");
        factory.fail_stream("general");

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "create-fail", "agent": "build", "prompt": "p"},
                    {"id": "stream-fail", "agent": "general", "prompt": "p"}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_done, 0);
        assert_eq!(state.tasks_failed, 2);
        let create_error = &state.nodes["create-fail"].failed[0].error;
        assert!(
            create_error.contains("failed to create agent 'build'"),
            "{create_error}"
        );
        assert!(
            !state.nodes["stream-fail"].failed[0].error.is_empty(),
            "the stream failure surfaces as a task failure"
        );
    }

    #[tokio::test]
    async fn one_failing_task_does_not_fail_the_run() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &[&format!("{ERROR_MARKER}boom"), "fine"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "work", "agent": "build", "for_each": ["a", "b"], "prompt": "p"}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_done, 1);
        assert_eq!(state.tasks_failed, 1);
        let failed = &state.nodes["work"].failed;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].index, 0);
        assert_eq!(failed[0].item, json!("a"));
        assert!(failed[0].error.contains("boom"));
        // The failed task's session is still recorded.
        assert_eq!(state.nodes["work"].sessions.len(), 2);
        assert!(!state.nodes["work"].sessions[0].is_empty());
    }

    #[tokio::test]
    async fn review_passes_on_the_first_try() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["the draft"]);
        factory.script("general", &["PASS looks good"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "write", "agent": "build", "prompt": "write",
                     "review": {"agent": "general", "prompt": "check {{output}}"}}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["write"].outputs, vec!["the draft"]);
        assert_eq!(state.tasks_attempted, 2);
        let calls = factory.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].base, "build");
        assert_eq!(calls[1].base, "general");
    }

    #[tokio::test]
    async fn review_redo_retries_with_feedback_then_passes() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["draft one", "draft two"]);
        factory.script("general", &["FAIL needs work", "PASS now good"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "write", "agent": "build", "prompt": "write",
                     "review": {"agent": "general", "prompt": "check {{output}}",
                                "pass_if": "PASS", "max_redos": 1}}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.nodes["write"].outputs, vec!["draft two"]);
        // Worker + reviewer + redo worker + redo reviewer.
        assert_eq!(state.tasks_attempted, 4);
        assert_eq!(factory.calls.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn reviewer_templates_receive_the_item_and_index_allowed_by_the_spec() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["answer"]);
        factory.script("general", &["PASS"]);
        let state = run_spec(
            json!({"nodes":[{"id":"a","agent":"build","prompt":"solve {{item}}","for_each":["x"],
            "review":{"agent":"general","prompt":"check {{item}} #{{index}}: {{output}}"}}]}),
            &factory,
        )
        .await;
        assert_eq!(state.tasks_done, 1);
        let prompts: Vec<String> = factory
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter_map(|request| {
                request.iter().rev().find_map(|message| {
                    if let gewu_core::types::Message::User { content } = message {
                        Some(
                            content
                                .iter()
                                .filter_map(|part| {
                                    if let gewu_core::types::ContentPart::Text { text } = part {
                                        Some(text.as_str())
                                    } else {
                                        None
                                    }
                                })
                                .collect(),
                        )
                    } else {
                        None
                    }
                })
            })
            .collect();
        assert_eq!(prompts, ["solve x", "check x #0: answer"]);
    }

    #[tokio::test]
    async fn the_run_budget_caps_main_review_and_redo_calls_together() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("general", &["REJECT"]);
        let state = run_spec(
            json!({"max_concurrency":1,"nodes":[{"id":"a","agent":"build","prompt":"p",
            "review":{"agent":"general","prompt":"{{output}}","max_redos":100}}]}),
            &factory,
        )
        .await;
        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_attempted, 50);
        assert_eq!(factory.calls.lock().unwrap().len(), 50);
        assert_eq!(state.nodes["a"].failed.len(), 1);
        assert!(
            state.nodes["a"].failed[0]
                .error
                .contains("budget exhausted")
        );
    }

    #[tokio::test]
    async fn review_redo_exhaustion_fails_the_task() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["draft one", "draft two"]);
        factory.script("general", &["FAIL no"]);

        let state = run_spec(
            json!({
                "nodes": [
                    {"id": "write", "agent": "build", "prompt": "write",
                     "review": {"agent": "general", "prompt": "check {{output}}",
                                "max_redos": 1}}
                ]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_done, 0);
        assert_eq!(state.tasks_failed, 1);
        let failed = &state.nodes["write"].failed;
        assert!(failed[0].error.contains("review rejected after 1 redo(s)"));
        assert!(failed[0].error.contains("FAIL no"));
    }

    #[tokio::test]
    async fn parallel_nodes_keep_independent_item_concurrency_limits() {
        let factory = Arc::new(ScriptedFactory::new(Duration::from_millis(30)));
        let state = run_spec(
            json!({"max_concurrency":2,"nodes":[
            {"id":"start","agent":"build","prompt":"p"},
            {"id":"a","agent":"build","prompt":"p","for_each":[1,2,3,4]},
            {"id":"b","agent":"build","prompt":"p","for_each":[1,2,3,4]}],
            "edges":[["start","a"],["start","b"]]}),
            &factory,
        )
        .await;
        assert_eq!(state.status, RunStatus::Completed);
        assert_eq!(state.tasks_done, 9);
        assert_eq!(factory.peak.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn a_zero_timeout_times_out_before_any_task() {
        let factory = Arc::new(ScriptedFactory::new(Duration::from_millis(50)));
        let state = run_spec(
            json!({
                "timeout_secs": 0,
                "nodes": [{"id": "work", "agent": "build", "prompt": "p"}]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::TimedOut);
        assert_eq!(state.tasks_attempted, 0);
        assert!(factory.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_step_limit_fails_runaway_loops() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["ok"]);

        let state = run_spec(
            json!({
                "max_steps": 3,
                "nodes": [{"id": "work", "agent": "build", "prompt": "p"}],
                "edges": [["work", "work"]]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Failed);
        let error = state.error.expect("the failure explains itself");
        assert!(error.contains("step limit"), "{error}");
        // Three supersteps ran before the limit ended the loop; each
        // execution overwrote the node's outcome, the counter does not.
        assert_eq!(state.nodes["work"].outputs, vec!["ok"]);
        assert_eq!(state.tasks_attempted, 3);
    }

    #[tokio::test]
    async fn cancel_stops_the_run() {
        let factory = Arc::new(ScriptedFactory::new(Duration::from_millis(300)));
        let spec: WorkflowSpec = serde_json::from_value(json!({
            "nodes": [
                {"id": "first", "agent": "build", "for_each": ["a", "b"], "prompt": "p"},
                {"id": "second", "agent": "build", "prompt": "p"}
            ]
        }))
        .unwrap();
        let state = Arc::new(Mutex::new(RunState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = tokio::spawn(engine::run(
            spec,
            factory.clone(),
            "parent".to_string(),
            cancel.clone(),
            state.clone(),
        ));

        // Wait until a task is actually executing, then cancel: the first
        // node still finishes (its tasks are in flight), the second never
        // records an outcome.
        while factory.running.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        cancel.store(true, Ordering::SeqCst);
        handle.await.unwrap();

        let guard = state.lock().unwrap();
        assert_eq!(guard.status, RunStatus::Canceled);
        assert!(guard.nodes.contains_key("first"));
        assert!(!guard.nodes.contains_key("second"));
        assert_eq!(guard.tasks_attempted, 2);
    }

    #[tokio::test]
    async fn entry_point_selects_the_first_node() {
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("general", &["second first"]);
        factory.script("build", &["then this"]);

        let state = run_spec(
            json!({
                "entry": "second",
                "nodes": [
                    {"id": "first", "agent": "build", "prompt": "p"},
                    {"id": "second", "agent": "general", "prompt": "p"},
                    {"id": "third", "agent": "build", "prompt": "p"}
                ],
                "edges": [["second", "third"]]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        // second ran first and routed to third; first is unreachable.
        assert_eq!(state.nodes["second"].outputs, vec!["second first"]);
        assert_eq!(state.nodes["third"].outputs, vec!["then this"]);
        assert!(!state.nodes.contains_key("first"));
    }

    #[tokio::test]
    async fn references_to_nodes_that_have_not_run_fail_the_task() {
        // The entry node references itself: on its first pass there is no
        // outcome yet, so the prompt cannot render.
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["unused"]);

        let state = run_spec(
            json!({
                "nodes": [{"id": "work", "agent": "build",
                           "prompt": "prior={{nodes.work.outputs}}"}]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::Completed);
        let error = &state.nodes["work"].failed[0].error;
        assert!(error.contains("template error"), "{error}");
        assert!(error.contains("has not run yet"), "{error}");
        assert!(factory.calls.lock().unwrap().is_empty());
    }

    /// Guards against the compile step regressing into unbounded loops:
    /// the timeout must abort in-flight node work.
    #[tokio::test]
    async fn timeout_aborts_mid_run_nodes() {
        let factory = Arc::new(ScriptedFactory::new(Duration::from_secs(60)));
        let started = Instant::now();
        let state = run_spec(
            json!({
                "timeout_secs": 1,
                "nodes": [{"id": "slow", "agent": "build", "prompt": "p"}]
            }),
            &factory,
        )
        .await;

        assert_eq!(state.status, RunStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn graph_deadline_drains_owned_tools_and_leaves_the_incomplete_node_unpublished() {
        let factory = Arc::new(crate::workflow::testutil::DrainingFactory::default());
        let spec = serde_json::from_value(
            json!({"timeout_secs":1,"nodes":[{"id":"a","agent":"build","prompt":"p"}]}),
        )
        .unwrap();
        let state = Arc::new(Mutex::new(RunState::default()));
        let task = tokio::spawn(run(
            spec,
            factory.clone(),
            "parent".into(),
            Arc::new(AtomicBool::new(false)),
            state.clone(),
        ));
        factory.entered.notified().await;
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::time::timeout(Duration::from_secs(2), factory.cleaning.notified())
            .await
            .expect("deadline must retain owned cleanup");
        assert!(!task.is_finished());
        factory.release.notify_one();
        task.await.unwrap();
        let state = state.lock().unwrap();
        assert_eq!(state.status, RunStatus::TimedOut);
        assert_eq!(state.tasks_attempted, 1);
        assert!(state.nodes.is_empty());
        assert!(factory.cleaned.load(Ordering::SeqCst));
    }
}
