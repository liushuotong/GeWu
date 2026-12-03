//! Workflow policy compiled onto the shared graph driver; no local task scheduler.

use super::{
    engine::RunState,
    graph_state::{NodeOutcome, TaskFailure, WorkflowState},
    planning::{PlannedEdge, plan_graph, plan_items, render_item},
    spec::{InlineAgent, MAX_TASKS_PER_RUN, NodeSpec, WorkflowSpec},
    template::{TemplateVars, render},
};
use crate::task::{AgentFactory, AgentOverrides};
use futures_util::{FutureExt, StreamExt};
use gewu_core::types::AgentEvent;
use gewu_graph::{
    CompiledGraph, END, GraphSend, NodeError, NodeResult, State,
    graph::plan::{
        BindingRef, BindingRegistry, GraphPlan, PlanError, PlanJoin, PlanNode, PlanRoute,
    },
    runtime::{NodeContext, NodePolicy, RunPolicy},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

type TaskOutcome = Result<(String, String), (String, Option<String>)>;
type ItemResults = BTreeMap<usize, (Value, TaskOutcome)>;
type PartialNodes = Arc<Mutex<BTreeMap<String, ItemResults>>>;

pub(super) struct Adapter {
    pub graph: CompiledGraph<RuntimeState>,
    partial: PartialNodes,
}

impl Adapter {
    pub fn publish_cancelled(&self, live: &mut RunState) {
        for (id, results) in self.partial.lock().unwrap().iter() {
            let outcome = node_outcome(results.clone());
            live.tasks_done += outcome.outputs.len();
            live.tasks_failed += outcome.failed.len();
            live.nodes.insert(id.clone(), outcome);
        }
    }
}

fn node_outcome(results: ItemResults) -> NodeOutcome {
    let mut outcome = NodeOutcome::default();
    for (index, (item, result)) in results {
        match result {
            Ok((output, session)) => {
                outcome.outputs.push(output);
                outcome.sessions.push(session);
            }
            Err((error, session)) => {
                outcome.failed.push(TaskFailure { index, item, error });
                outcome.sessions.push(session.unwrap_or_default());
            }
        }
    }
    outcome
}

pub(super) async fn executable_identity() -> Result<String, String> {
    static IDENTITY: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    tokio::task::spawn_blocking(|| {
        IDENTITY
            .get_or_init(|| {
                use sha2::{Digest, Sha256};
                use std::io::Read;
                let mut file =
                    std::fs::File::open(std::env::current_exe().map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                let mut digest = Sha256::new();
                let mut buffer = [0u8; 65536];
                loop {
                    let size = file.read(&mut buffer).map_err(|e| e.to_string())?;
                    if size == 0 {
                        break;
                    }
                    digest.update(&buffer[..size]);
                }
                Ok(format!("sha256:{:x}", digest.finalize()))
            })
            .clone()
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Item {
    index: usize,
    value: Value,
    prompt: String,
    outcome: Option<TaskOutcome>,
    redos: u32,
    finished: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct RuntimeState {
    workflow: WorkflowState,
    task: Option<Item>,
    results: ItemResults,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Update {
    workflow: WorkflowState,
    task: Option<Item>,
    results: ItemResults,
    clear_results: bool,
}

impl State for RuntimeState {
    type Partial = Update;
    fn merge(&self, update: Update) -> Self {
        let mut next = self.clone();
        next.workflow = next.workflow.merge(update.workflow);
        if update.task.is_some() {
            next.task = update.task;
        }
        if update.clear_results {
            next.results.clear();
        }
        next.results.extend(update.results);
        next
    }
    fn merge_branch(&self, branch: Self) -> Self {
        self.merge(Update {
            workflow: branch.workflow,
            results: branch.results,
            ..Default::default()
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Config {
    node: NodeSpec,
    agents: BTreeMap<String, InlineAgent>,
    lanes: usize,
}

fn config(context: &NodeContext) -> Result<Config, NodeError> {
    serde_json::from_value(context.config.clone())
        .map_err(|e| NodeError::new("INVALID_WORKFLOW_CONFIG", e.to_string(), false))
}

fn task(state: &RuntimeState) -> Result<Item, NodeError> {
    state
        .task
        .clone()
        .ok_or_else(|| NodeError::new("MISSING_WORKFLOW_ITEM", "Item input is missing", false))
}

fn updated(item: Item) -> NodeResult<RuntimeState> {
    NodeResult::Partial(Update {
        task: Some(item),
        ..Default::default()
    })
}

fn binding(id: &str) -> BindingRef {
    BindingRef {
        id: id.into(),
        version: 1,
    }
}

fn node(id: &str, handler: &str, config: &Value) -> PlanNode {
    PlanNode {
        settle_failure: false,
        dependencies: Vec::new(),
        id: id.into(),
        handler: Some(binding(handler)),
        subgraph: None,
        config: config.clone(),
        output: None,
        validators: vec![],
        cleanup: None,
        policy: NodePolicy::default(),
    }
}

fn plan(id: &str, entry: &str, nodes: Vec<PlanNode>) -> GraphPlan {
    GraphPlan {
        schema_version: 1,
        id: id.into(),
        revision: 1,
        state_schema: binding("workflow-state"),
        entry: entry.into(),
        nodes,
        edges: vec![],
        joins: vec![],
        routes: vec![],
        exports: BTreeMap::new(),
        max_steps: 2 * MAX_TASKS_PER_RUN + 3,
        run_policy: RunPolicy::default(),
    }
}

struct ActiveCall {
    abort: Arc<AtomicBool>,
    handle: tokio::sync::Mutex<tokio::task::JoinHandle<()>>,
}

#[derive(Clone)]
struct Executor {
    factory: Arc<dyn AgentFactory>,
    live: Arc<Mutex<RunState>>,
    calls: Arc<Mutex<BTreeMap<String, Arc<ActiveCall>>>>,
    partial: PartialNodes,
}

impl Executor {
    async fn call(
        &self,
        context: NodeContext,
        base: String,
        overrides: AgentOverrides,
        prompt: String,
        main_item: Option<usize>,
    ) -> TaskOutcome {
        {
            let mut live = self.live.lock().unwrap();
            if live.tasks_attempted >= MAX_TASKS_PER_RUN {
                return Err((
                    format!(
                        "workflow task budget exhausted ({MAX_TASKS_PER_RUN} agent calls per run)"
                    ),
                    None,
                ));
            }
            live.tasks_attempted += 1;
        }
        let abort = Arc::new(AtomicBool::new(false));
        let stop = abort.clone();
        let factory = self.factory.clone();
        let partial = self.partial.clone();
        let node_id = match config(&context) {
            Ok(cfg) => cfg.node.id,
            Err(error) => return Err((error.message, None)),
        };
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let token = context.attempt_token.clone();
        let handle = tokio::spawn(async move {
            let call = async {
                let creation = factory.create_with_in(
                    &base,
                    &overrides,
                    context.invocation.session_id.as_deref().unwrap_or(""),
                    context.invocation.working_directory.clone(),
                );
                let (mut agent, session) = tokio::select! { biased;
                    _ = context.cancel.cancelled() => return Err(("canceled".into(), None)),
                    result = creation => result.map_err(|e| (format!("failed to create agent '{base}': {e}"), None))?,
                };
                if let Some(index) = main_item
                    && let Some((_, result)) = partial
                        .lock()
                        .unwrap()
                        .get_mut(&node_id)
                        .and_then(|items| items.get_mut(&index))
                {
                    *result = Err(("canceled".into(), Some(session.clone())));
                }
                agent.set_tool_abort(stop.clone());
                drive_agent(&mut agent, &prompt, stop)
                    .await
                    .map(|output| (output, session.clone()))
                    .map_err(|error| (error, Some(session)))
            };
            let result = std::panic::AssertUnwindSafe(call)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(("agent execution panicked".into(), None)));
            let _ = sender.send(result);
        });
        self.calls.lock().unwrap().insert(
            token,
            Arc::new(ActiveCall {
                abort,
                handle: tokio::sync::Mutex::new(handle),
            }),
        );
        receiver
            .await
            .unwrap_or_else(|_| Err(("agent execution task lost".into(), None)))
    }

    async fn cleanup(&self, context: NodeContext) -> Result<(), NodeError> {
        let call = self
            .calls
            .lock()
            .unwrap()
            .get(&context.attempt_token)
            .cloned();
        if let Some(call) = call {
            call.abort.store(true, Ordering::SeqCst);
            let result = (&mut *call.handle.lock().await).await;
            self.calls.lock().unwrap().remove(&context.attempt_token);
            result.map_err(|e| NodeError::new("AGENT_CLEANUP_FAILED", e.to_string(), false))?;
        }
        Ok(())
    }
}

async fn drive_agent(
    agent: &mut gewu_core::Agent,
    prompt: &str,
    abort: Arc<AtomicBool>,
) -> Result<String, String> {
    let mut stream = Box::pin(agent.ask(prompt));
    let mut output = String::new();
    let mut tools = 0usize;
    let mut tick = tokio::time::interval(Duration::from_millis(10));
    loop {
        if tools == 0 && abort.load(Ordering::SeqCst) {
            return Err("canceled".into());
        }
        let event = tokio::select! { biased;
            _ = tick.tick() => continue,
            event = stream.next() => event,
        };
        match event {
            Some(Ok(AgentEvent::ContentDelta { delta })) => output.push_str(&delta),
            Some(Ok(AgentEvent::Finish { response })) => output = response,
            Some(Ok(AgentEvent::ToolStart { .. })) => tools += 1,
            Some(Ok(AgentEvent::ToolFinish { .. })) => tools = tools.saturating_sub(1),
            Some(Ok(AgentEvent::Error { error })) => return Err(error),
            Some(Err(error)) => return Err(error.to_string()),
            Some(Ok(_)) => {}
            None => return Ok(output),
        }
    }
}

fn resolve_agent(name: &str, agents: &BTreeMap<String, InlineAgent>) -> (String, AgentOverrides) {
    match agents.get(name) {
        Some(agent) => (
            agent.base.clone(),
            AgentOverrides {
                instructions: agent.instructions.clone(),
                tools: agent.tools.clone(),
            },
        ),
        None => (name.into(), AgentOverrides::default()),
    }
}

pub(super) fn compile(
    spec: &WorkflowSpec,
    factory: Arc<dyn AgentFactory>,
    live: Arc<Mutex<RunState>>,
    build: String,
) -> Result<Adapter, PlanError> {
    let mut registry = BindingRegistry::new(build)?;
    registry.register_state_schema(
        "workflow-state",
        1,
        json!({"type":"object", "required":["workflow","task","results"]}),
    )?;
    let partial: PartialNodes = Arc::new(Mutex::new(BTreeMap::new()));
    let executor = Executor {
        factory,
        live: live.clone(),
        calls: Arc::new(Mutex::new(BTreeMap::new())),
        partial: partial.clone(),
    };
    registry.register_cleanup("workflow-agent", 1, {
        let executor = executor.clone();
        move |ctx| {
            let executor = executor.clone();
            async move { executor.cleanup(ctx).await }
        }
    })?;
    let expand_live = live.clone();
    let expand_partial = partial.clone();
    registry.register_handler("workflow-expand", 1, move |state: RuntimeState, ctx| {
        let live = expand_live.clone();
        let partial = expand_partial.clone();
        async move {
            let cfg = match config(&ctx) {
                Ok(cfg) => cfg,
                Err(error) => return NodeResult::Fail(error),
            };
            {
                let mut live = live.lock().unwrap();
                live.current_node = Some(cfg.node.id.clone());
                live.active_nodes.insert(cfg.node.id.clone());
            }
            let mut sends = vec![GraphSend("empty".into(), RuntimeState::default())];
            let mut pending = ItemResults::new();
            for (index, item) in plan_items(&cfg.node, &state.workflow)
                .into_iter()
                .enumerate()
            {
                let (prompt, outcome) = match item.prompt {
                    Ok(prompt) => (prompt, None),
                    Err(error) => (String::new(), Some(Err((error, None)))),
                };
                let value = item.item.unwrap_or(Value::Null);
                pending.insert(
                    index,
                    (
                        value.clone(),
                        outcome
                            .clone()
                            .unwrap_or_else(|| Err(("canceled".into(), None))),
                    ),
                );
                sends.push(GraphSend(
                    format!("item-{}", index % cfg.lanes),
                    RuntimeState {
                        task: Some(Item {
                            index,
                            value,
                            prompt,
                            outcome,
                            redos: 0,
                            finished: false,
                        }),
                        ..Default::default()
                    },
                ));
            }
            partial.lock().unwrap().insert(cfg.node.id, pending);
            NodeResult::Send(sends)
        }
    })?;
    registry.register_handler("workflow-empty", 1, |_, _| async {
        NodeResult::Partial(Update::default())
    })?;
    registry.register_handler("workflow-work", 1, {
        let executor = executor.clone();
        move |state: RuntimeState, ctx| {
            let executor = executor.clone();
            async move {
                let (mut item, cfg) = match task(&state).and_then(|item| Ok((item, config(&ctx)?)))
                {
                    Ok(value) => value,
                    Err(error) => return NodeResult::Fail(error),
                };
                if item.outcome.is_none() {
                    let (base, overrides) = resolve_agent(&cfg.node.agent, &cfg.agents);
                    item.outcome = Some(
                        executor
                            .call(ctx, base, overrides, item.prompt.clone(), Some(item.index))
                            .await,
                    );
                }
                item.finished =
                    cfg.node.review.is_none() || item.outcome.as_ref().is_some_and(Result::is_err);
                updated(item)
            }
        }
    })?;
    registry.register_handler("workflow-review", 1, move |state: RuntimeState, ctx| {
        let executor = executor.clone();
        async move {
            let (mut item, cfg) = match task(&state).and_then(|item| Ok((item, config(&ctx)?))) {
                Ok(value) => value,
                Err(error) => return NodeResult::Fail(error),
            };
            let Some(review) = cfg.node.review else {
                return NodeResult::Fail(NodeError::new("MISSING_REVIEW", "Review policy missing", false));
            };
            let Some(Ok((output, session))) = item.outcome.clone() else {
                return NodeResult::Fail(NodeError::new("MISSING_TASK_OUTPUT", "Reviewer requires task output", false));
            };
            let prompt = render(&review.prompt, &TemplateVars {
                output: Some(output),
                item: cfg.node.for_each.as_ref().map(|_| render_item(&item.value)),
                index: cfg.node.for_each.as_ref().map(|_| item.index),
                ..Default::default()
            });
            let verdict = match prompt {
                Err(error) => Err(format!("template error in review prompt: {error}")),
                Ok(prompt) => {
                    let (base, overrides) = resolve_agent(&review.agent, &cfg.agents);
                    executor.call(ctx, base, overrides, prompt, None).await
                        .map(|(verdict, _)| verdict)
                        .map_err(|(error, _)| error)
                }
            };
            item.finished = true;
            match verdict {
                Ok(verdict) if verdict.trim_start().starts_with(&review.pass_if) => {},
                Ok(verdict) if item.redos < review.max_redos => {
                    item.prompt = format!("{}\n\nA reviewer rejected the previous attempt with this feedback:\n{verdict}\nRedo the task and address the feedback.", item.prompt);
                    item.redos += 1;
                    item.outcome = None;
                    item.finished = false;
                },
                Ok(verdict) => {
                    item.outcome = Some(Err((format!("review rejected after {} redo(s): {verdict}", review.max_redos), Some(session))));
                },
                Err(error) => item.outcome = Some(Err((error, Some(session)))),
            }
            updated(item)
        }
    })?;
    let finish_partial = partial.clone();
    registry.register_handler(
        "workflow-finish-item",
        1,
        move |state: RuntimeState, ctx| {
            let partial = finish_partial.clone();
            async move {
                let item = match task(&state) {
                    Ok(item) => item,
                    Err(error) => return NodeResult::Fail(error),
                };
                let Some(outcome) = item.outcome else {
                    return NodeResult::Fail(NodeError::new(
                        "MISSING_TASK_OUTCOME",
                        "Item did not settle",
                        false,
                    ));
                };
                let cfg = match config(&ctx) {
                    Ok(cfg) => cfg,
                    Err(error) => return NodeResult::Fail(error),
                };
                if let Some(items) = partial.lock().unwrap().get_mut(&cfg.node.id) {
                    items.insert(item.index, (item.value.clone(), outcome.clone()));
                }
                NodeResult::Partial(Update {
                    results: BTreeMap::from([(item.index, (item.value, outcome))]),
                    ..Default::default()
                })
            }
        },
    )?;
    let collect_partial = partial.clone();
    registry.register_handler("workflow-collect", 1, move |state: RuntimeState, ctx| {
        let live = live.clone();
        let partial = collect_partial.clone();
        async move {
            let cfg = match config(&ctx) {
                Ok(cfg) => cfg,
                Err(error) => return NodeResult::Fail(error),
            };
            let outcome = node_outcome(state.results);
            {
                let mut live = live.lock().unwrap();
                live.active_nodes.remove(&cfg.node.id);
                live.tasks_done += outcome.outputs.len();
                live.tasks_failed += outcome.failed.len();
                live.nodes.insert(cfg.node.id.clone(), outcome.clone());
            }
            partial.lock().unwrap().remove(&cfg.node.id);
            NodeResult::Partial(Update {
                workflow: WorkflowState {
                    nodes: BTreeMap::from([(cfg.node.id, outcome)]),
                },
                clear_results: true,
                ..Default::default()
            })
        }
    })?;
    registry.register_router("workflow-after-work", 1, |state: &RuntimeState, _| {
        if state.task.as_ref().is_none_or(|task| task.finished) {
            "finish"
        } else {
            "review"
        }
        .into()
    })?;
    registry.register_router("workflow-after-review", 1, |state: &RuntimeState, _| {
        if state.task.as_ref().is_none_or(|task| task.finished) {
            "finish"
        } else {
            "work"
        }
        .into()
    })?;

    let routing = plan_graph(spec);
    let mut root = plan("interactive-workflow", &routing.entry, vec![]);
    root.max_steps = routing.max_steps;
    root.run_policy.timeout_ms = Some(spec.timeout_secs().saturating_mul(1000));
    for spec_node in &spec.nodes {
        let cfg = json!({"node": spec_node, "agents": spec.agents, "lanes": spec.concurrency()});
        let mut work = node("work", "workflow-work", &cfg);
        work.cleanup = Some(binding("workflow-agent"));
        let mut review = node("review", "workflow-review", &cfg);
        review.cleanup = Some(binding("workflow-agent"));
        let mut item = plan(
            "workflow-item",
            "work",
            vec![work, review, node("finish", "workflow-finish-item", &cfg)],
        );
        item.routes = vec![
            PlanRoute {
                source: "work".into(),
                router: binding("workflow-after-work"),
                config: Value::Null,
                path_map: BTreeMap::from([
                    ("finish".into(), "finish".into()),
                    ("review".into(), "review".into()),
                ]),
            },
            PlanRoute {
                source: "review".into(),
                router: binding("workflow-after-review"),
                config: Value::Null,
                path_map: BTreeMap::from([
                    ("finish".into(), "finish".into()),
                    ("work".into(), "work".into()),
                ]),
            },
        ];
        let mut scope = plan(
            "workflow-node",
            "expand",
            vec![
                node("expand", "workflow-expand", &cfg),
                node("empty", "workflow-empty", &cfg),
                node("collect", "workflow-collect", &cfg),
            ],
        );
        scope.edges.push(("empty".into(), "collect".into()));
        for lane in 0..spec.concurrency() {
            let key = format!("workflow-item:{}:{lane}", spec_node.id);
            let mut lane_node = node(&format!("item-{lane}"), "", &cfg);
            lane_node.handler = None;
            lane_node.subgraph = Some(Box::new(item.clone()));
            lane_node.policy.reservations = vec![key];
            scope.edges.push((lane_node.id.clone(), "collect".into()));
            scope.nodes.push(lane_node);
        }
        let mut outer = node(&spec_node.id, "", &Value::Null);
        outer.handler = None;
        outer.subgraph = Some(Box::new(scope));
        root.nodes.push(outer);
    }
    for edge in routing.edges {
        match edge {
            PlannedEdge::Direct { source, target } => root.edges.push((source, target)),
            PlannedEdge::Join { sources, target } => root.joins.push(PlanJoin { sources, target }),
        }
    }
    for (index, route) in routing.routes.into_iter().enumerate() {
        let id = format!("workflow-route-{index}");
        let source = route.source.clone();
        let path_map = route.map.clone();
        registry.register_router(&id, 1, move |state: &RuntimeState, _| {
            route.target(&state.workflow)
        })?;
        root.routes.push(PlanRoute {
            source,
            router: binding(&id),
            config: json!(spec.conditional_edges),
            path_map: path_map
                .into_values()
                .map(|target| (target.clone(), target))
                .chain([(END.into(), END.into())])
                .collect(),
        });
    }
    Ok(Adapter {
        graph: root.validate_and_bind(&registry)?,
        partial,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::testutil::ScriptedFactory;
    use gewu_graph::{
        runtime::{GraphRuntime, InvocationContext},
        store::{GraphStore, memory::MemoryStore},
    };
    use serde_json::json;
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[tokio::test]
    async fn executable_identity_matches_the_running_binary() {
        let start = std::time::Instant::now();
        let identity = executable_identity().await.unwrap();
        eprintln!("Cold executable hashing: {:?}", start.elapsed());
        let output = tokio::process::Command::new("sha256sum")
            .arg(std::env::current_exe().unwrap())
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            identity,
            format!(
                "sha256:{}",
                String::from_utf8(output.stdout)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
            )
        );
    }

    #[tokio::test]
    async fn item_calls_and_reviewer_redos_are_separate_shared_activations() {
        let spec = serde_json::from_value(json!({
            "max_concurrency": 1,
            "nodes": [{"id": "a", "agent": "build", "prompt": "work {{item}}", "for_each": ["x", "y"],
                "review": {"agent": "general", "prompt": "review {{output}}", "max_redos": 1}}]
        })).unwrap();
        let factory = Arc::new(ScriptedFactory::new(Duration::ZERO));
        factory.script("build", &["draft", "fixed", "second"]);
        factory.script(
            "general",
            &["REJECT: repair it", "PASS: good", "PASS: good"],
        );
        let live = Arc::new(Mutex::new(RunState::default()));
        let graph = compile(
            &spec,
            factory,
            live.clone(),
            "test-executable-sha256".into(),
        )
        .unwrap();
        let store = Arc::new(MemoryStore::default());
        GraphRuntime::new(graph.graph)
            .with_store(store.clone())
            .with_invocation(InvocationContext {
                session_id: Some("owner".into()),
                ..Default::default()
            })
            .run("workflow", RuntimeState::default())
            .await
            .unwrap();
        let mut pending = vec!["workflow".to_string()];
        let (mut work, mut review) = (0, 0);
        while let Some(id) = pending.pop() {
            let record = store.get(&id).await.unwrap();
            assert!(record.binding.is_some());
            for activation in record.activations.values() {
                if activation.node == "work" {
                    work += activation.attempts.len();
                }
                if activation.node == "review" {
                    review += activation.attempts.len();
                }
                if let Some(child) = &activation.child {
                    pending.push(child.child_instance_id.clone());
                }
            }
        }
        assert_eq!((work, review), (3, 3));
        let live = live.lock().unwrap();
        assert_eq!(live.tasks_attempted, 6);
        assert_eq!(live.nodes["a"].outputs, ["fixed", "second"]);
        assert_eq!(live.nodes["a"].sessions.len(), 2);
    }
}
