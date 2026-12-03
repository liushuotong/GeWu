//! Shared node execution context and managed lifecycle.

use crate::{
    CompiledGraph, GraphError, NodeError, NodeResult, State,
    graph::{
        execution::{ExecutionState, ScheduledTask, TaskOutcome, TaskResult},
        state_graph::ExecutionEvent,
    },
    store::{
        ActivationRecord, AttemptKey, GraphStore, InstanceRecord, Settlement, StoreCommand,
        memory::MemoryStore,
    },
    validation::invalid,
};
use futures::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::{
    collections::BTreeMap,
    future::Future,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AttemptFeedback {
    pub error: Option<crate::NodeError>,
    pub candidate: Option<serde_json::Value>,
}

/// Attempt-local identity and inputs. Live cancellation is never serialized.
#[derive(Debug, Clone)]
pub struct NodeContext {
    pub instance_id: String,
    pub activation_id: String,
    pub attempt: u32,
    pub work_dir: Option<PathBuf>,
    pub output_dir: Option<PathBuf>,
    pub cancel: CancellationToken,
    pub deadline_ms: Option<i64>,
    pub previous: Option<AttemptFeedback>,
    pub config: Value,
    pub observations: Option<mpsc::Sender<(String, Value)>>,
}

impl Default for NodeContext {
    fn default() -> Self {
        Self {
            instance_id: uuid::Uuid::new_v4().to_string(),
            activation_id: uuid::Uuid::new_v4().to_string(),
            attempt: 1,
            work_dir: None,
            output_dir: None,
            cancel: CancellationToken::new(),
            deadline_ms: None,
            previous: None,
            config: Value::Null,
            observations: None,
        }
    }
}

impl NodeContext {
    /// Source-event identity, not provider request identity, controls deduplication.
    pub async fn observe(&self, source_event_id: String, data: Value) -> Result<(), GraphError> {
        let sender = self
            .observations
            .as_ref()
            .ok_or_else(|| invalid("Runtime observation sink unavailable"))?;
        sender
            .send((source_event_id, data))
            .await
            .map_err(|_| invalid("Attempt observation sink closed"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NodePolicy {
    pub max_attempts: u32,
    pub backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub attempt_timeout_ms: Option<u64>,
    pub total_timeout_ms: Option<u64>,
    pub cleanup_timeout_ms: u64,
    pub resources: Vec<String>,
}

impl Default for NodePolicy {
    fn default() -> Self {
        Self {
            max_attempts: 1,
            backoff_ms: 0,
            max_backoff_ms: 30_000,
            attempt_timeout_ms: None,
            total_timeout_ms: None,
            cleanup_timeout_ms: 10_000,
            resources: Vec::new(),
        }
    }
}

impl NodePolicy {
    pub(crate) fn validate(&self) -> Result<(), GraphError> {
        if self.max_attempts == 0
            || self.backoff_ms > self.max_backoff_ms
            || self.cleanup_timeout_ms == 0
            || self.resources.iter().any(String::is_empty)
            || self
                .resources
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                != self.resources.len()
        {
            return Err(invalid("Invalid node attempt/resource policy"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunPolicy {
    pub timeout_ms: Option<u64>,
    pub max_activations: usize,
    pub capacities: BTreeMap<String, usize>,
}

impl Default for RunPolicy {
    fn default() -> Self {
        Self {
            timeout_ms: None,
            max_activations: 100_000,
            capacities: BTreeMap::new(),
        }
    }
}

impl RunPolicy {
    pub(crate) fn validate(&self) -> Result<(), GraphError> {
        if self.max_activations == 0
            || self
                .capacities
                .iter()
                .any(|(key, cap)| key.is_empty() || *cap == 0)
        {
            return Err(invalid("Invalid graph resource/activation policy"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    pub capacities: BTreeMap<String, usize>,
    pub workspace_root: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub lease_ms: u64,
    pub max_activations: usize,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            capacities: BTreeMap::new(),
            workspace_root: None,
            timeout_ms: None,
            lease_ms: 30_000,
            max_activations: 100_000,
        }
    }
}

#[derive(Default)]
struct Resources {
    capacities: BTreeMap<String, usize>,
    used: BTreeMap<String, usize>,
    queue: BTreeMap<u64, Vec<String>>,
    next: u64,
}

/// FIFO, all-or-nothing admission shared across graph invocations.
#[derive(Default)]
pub struct AdmissionController {
    state: Mutex<Resources>,
    changed: Notify,
}

impl AdmissionController {
    pub fn new(capacities: BTreeMap<String, usize>) -> Self {
        Self {
            state: Mutex::new(Resources {
                capacities,
                ..Default::default()
            }),
            changed: Notify::new(),
        }
    }

    pub fn in_use(&self, key: &str) -> usize {
        *self.state.lock().unwrap().used.get(key).unwrap_or(&0)
    }

    async fn acquire(self: &Arc<Self>, mut keys: Vec<String>) -> AdmissionGrant {
        keys.sort();
        keys.dedup();
        let ticket = {
            let mut state = self.state.lock().unwrap();
            let ticket = state.next;
            state.next += 1;
            state.queue.insert(ticket, keys.clone());
            ticket
        };
        let mut grant = AdmissionGrant {
            controller: self.clone(),
            ticket,
            keys,
            acquired: false,
            quarantined: false,
        };
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap();
                if state
                    .queue
                    .first_key_value()
                    .is_some_and(|(first, _)| *first == ticket)
                    && grant.keys.iter().all(|key| {
                        state.used.get(key).copied().unwrap_or(0)
                            < state.capacities.get(key).copied().unwrap_or(1)
                    })
                {
                    state.queue.remove(&ticket);
                    for key in &grant.keys {
                        *state.used.entry(key.clone()).or_default() += 1;
                    }
                    grant.acquired = true;
                    self.changed.notify_waiters();
                    return grant;
                }
            }
            notified.await;
        }
    }
}

struct AdmissionGrant {
    controller: Arc<AdmissionController>,
    ticket: u64,
    keys: Vec<String>,
    acquired: bool,
    quarantined: bool,
}

impl Drop for AdmissionGrant {
    fn drop(&mut self) {
        let mut state = self.controller.state.lock().unwrap();
        state.queue.remove(&self.ticket);
        if self.acquired && !self.quarantined {
            for key in &self.keys {
                *state.used.get_mut(key).unwrap() -= 1;
            }
        }
        self.controller.changed.notify_waiters();
    }
}

#[derive(Clone)]
struct Clock {
    epoch_ms: i64,
    started: tokio::time::Instant,
}
impl Clock {
    fn new() -> Self {
        Self {
            epoch_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .min(i64::MAX as u128) as i64,
            started: tokio::time::Instant::now(),
        }
    }
    fn now(&self) -> i64 {
        self.epoch_ms
            .saturating_add(self.started.elapsed().as_millis().min(i64::MAX as u128) as i64)
    }
}

#[derive(Clone)]
pub struct GraphRuntime<S: State> {
    graph: CompiledGraph<S>,
    store: Arc<dyn GraphStore>,
    options: RuntimeOptions,
    admission: Arc<AdmissionController>,
    cancel: CancellationToken,
    clock: Clock,
    depth: usize,
}

impl<S: State + 'static> GraphRuntime<S> {
    pub fn new(graph: CompiledGraph<S>) -> Self {
        let policy = graph.run_policy.clone().unwrap_or(RunPolicy {
            max_activations: usize::MAX,
            ..Default::default()
        });
        let options = RuntimeOptions {
            timeout_ms: policy.timeout_ms,
            max_activations: policy.max_activations,
            capacities: policy.capacities,
            ..Default::default()
        };
        let admission = Arc::new(AdmissionController::new(options.capacities.clone()));
        Self {
            graph,
            store: Arc::new(MemoryStore::default()),
            options,
            admission,
            cancel: CancellationToken::new(),
            clock: Clock::new(),
            depth: 0,
        }
    }
    pub fn with_store(mut self, store: Arc<dyn GraphStore>) -> Self {
        self.store = store;
        self
    }
    pub fn with_options(mut self, mut options: RuntimeOptions) -> Self {
        if let Some(policy) = &self.graph.run_policy {
            options.timeout_ms = match (options.timeout_ms, policy.timeout_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            options.max_activations = options.max_activations.min(policy.max_activations);
            for (key, cap) in &policy.capacities {
                options
                    .capacities
                    .entry(key.clone())
                    .and_modify(|value| *value = (*value).min(*cap))
                    .or_insert(*cap);
            }
        }
        self.admission = Arc::new(AdmissionController::new(options.capacities.clone()));
        self.options = options;
        self
    }
    pub fn with_admission(mut self, admission: Arc<AdmissionController>) -> Self {
        self.admission = admission;
        self
    }
    pub fn with_cancellation(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.clone()
    }
    pub fn admission(&self) -> Arc<AdmissionController> {
        self.admission.clone()
    }

    pub async fn run(&self, id: &str, input: S) -> Result<S, GraphError> {
        self.create(id, input).await?;
        self.resume(id).await
    }

    pub async fn create(&self, id: &str, input: S) -> Result<(), GraphError> {
        if self.depth > 10 {
            return Err(GraphError::SubgraphDepthLimitExceeded(10));
        }
        if self.options.lease_ms < 3
            || self
                .admission
                .state
                .lock()
                .unwrap()
                .capacities
                .values()
                .any(|value| *value == 0)
            || self.options.max_activations == 0
        {
            return Err(invalid("Invalid runtime limits"));
        }
        if self.store.is_durable() && self.graph.binding.is_none() {
            return Err(invalid("Durable graphs require registered plan bindings"));
        }
        if let Some(policy) = &self.graph.run_policy {
            let resources = self.admission.state.lock().unwrap();
            if policy
                .capacities
                .iter()
                .any(|(key, limit)| resources.capacities.get(key).copied().unwrap_or(1) > *limit)
            {
                return Err(invalid(
                    "Host admission would relax frozen graph capacities",
                ));
            }
        }
        if let Some(schema) = &self.graph.input_schema {
            schema
                .validate(&encode(&input)?)
                .map_err(|e| invalid(format!("Initial state schema violation: {e}")))?;
        }
        let cursor = ExecutionState::new(&self.graph, input)?;
        let now = self.clock.now();
        let next = self.activations(&cursor, now)?;
        self.store
            .create(InstanceRecord {
                id: id.into(),
                binding: self.graph.binding.clone(),
                manifest: self.graph.manifest.clone(),
                revision: 0,
                checkpoint: encode(&cursor)?,
                status: "running".into(),
                created_ms: now,
                deadline_ms: self.options.timeout_ms.map(|ms| add_ms(now, ms)),
                error: None,
                frontier: next.iter().map(|a| a.id.clone()).collect(),
                activations: next.into_iter().map(|a| (a.id.clone(), a)).collect(),
                activation_count: cursor.frontier.len(),
                events: Vec::new(),
                event_seq: 0,
            })
            .await
    }

    pub async fn resume(&self, id: &str) -> Result<S, GraphError> {
        self.resume_with_sink(id, |_| {}).await
    }

    pub(crate) async fn invoke_with_sink(
        &self,
        input: S,
        depth: usize,
        emit: impl FnMut(ExecutionEvent<S>) + Send,
    ) -> Result<S, GraphError> {
        let mut runtime = self.clone();
        runtime.depth = depth;
        let id = uuid::Uuid::new_v4().to_string();
        runtime.create(&id, input).await?;
        runtime.resume_with_sink(&id, emit).await
    }

    fn activations(
        &self,
        cursor: &ExecutionState<S>,
        now: i64,
    ) -> Result<Vec<ActivationRecord>, GraphError> {
        cursor
            .frontier
            .iter()
            .map(|task| {
                let handler = self
                    .graph
                    .nodes
                    .get(&task.node)
                    .ok_or_else(|| GraphError::NodeNotFound(task.node.clone()))?;
                Ok(ActivationRecord {
                    id: task.id.clone(),
                    node: task.node.clone(),
                    task: encode(task)?,
                    policy: handler.policy.clone(),
                    validators_required: handler.validators.len(),
                    created_ms: now,
                    available_at_ms: now,
                    status: "ready".into(),
                    attempts: Vec::new(),
                    error: None,
                })
            })
            .collect()
    }

    async fn resume_with_sink(
        &self,
        id: &str,
        mut emit: impl FnMut(ExecutionEvent<S>) + Send,
    ) -> Result<S, GraphError> {
        let first = self.store.get(id).await?;
        if first.binding != self.graph.binding || first.manifest != self.graph.manifest {
            return Err(invalid("Graph plan/schema/binding/build mismatch"));
        }
        self.verify_accepted(&first).await?;
        let initial: ExecutionState<S> = decode(first.checkpoint)?;
        emit(ExecutionEvent::Value(initial.state().clone()));
        loop {
            let instance = self.store.get(id).await?;
            let mut cursor: ExecutionState<S> = decode(instance.checkpoint.clone())?;
            if instance.status == "succeeded" {
                return Ok(cursor.state);
            }
            if instance.status != "running" {
                return Err(invalid(
                    instance.error.unwrap_or_else(|| instance.status.clone()),
                ));
            }
            let pending = cursor.pending(self.graph.max_steps)?;
            let mut work = Vec::new();
            for task in pending {
                let activation = &instance.activations[&task.id];
                if matches!(
                    activation.status.as_str(),
                    "accepted" | "failed" | "cleanup_required"
                ) {
                    continue;
                }
                emit(ExecutionEvent::TaskStart {
                    id: task.id.clone(),
                    name: task.node.clone(),
                });
                work.push(self.run_activation(id, task));
            }
            let failure = join_all(work).await.into_iter().find_map(Result::err);
            let instance = self.store.get(id).await?;
            if instance.checkpoint != encode(&cursor)? {
                continue;
            }
            if let Some(error) = failure {
                if instance.frontier.iter().all(|id| {
                    matches!(
                        instance.activations[id].status.as_str(),
                        "accepted" | "failed" | "cleanup_required"
                    )
                }) {
                    self.store
                        .apply(
                            id,
                            StoreCommand::Advance {
                                expected_revision: instance.revision,
                                checkpoint: instance.checkpoint.clone(),
                                next: Vec::new(),
                                status: "failed".into(),
                                error: Some(error.to_string()),
                                now_ms: self.clock.now(),
                            },
                        )
                        .await?;
                }
                return Err(error);
            }
            for activation_id in &instance.frontier {
                let activation = &instance.activations[activation_id];
                let task: ScheduledTask<S> = decode(activation.task.clone())?;
                let result = if let Some(attempt) = activation.attempts.last()
                    && let Some(output) = &attempt.output
                {
                    let result: TaskResult<S> = decode(output.clone())?;
                    let candidate = crate::graph::state_graph::candidate_value(&result)?;
                    let root = self.attempt_paths(&attempt.key).1.unwrap_or_default();
                    for receipt in &attempt.receipts {
                        receipt.verify(&candidate, &root)?;
                    }
                    result
                } else {
                    TaskResult::Node(NodeResult::Fail(
                        activation
                            .error
                            .clone()
                            .or_else(|| activation.attempts.last().and_then(|a| a.error.clone()))
                            .unwrap_or_else(|| {
                                NodeError::new(
                                    "INTERRUPTED",
                                    "Cleanup confirmation required",
                                    false,
                                )
                            }),
                    ))
                };
                cursor.record(TaskOutcome { task, result });
            }
            let result = cursor.advance(&self.graph, &mut emit).and_then(|()| {
                if let Some(schema) = &self.graph.input_schema {
                    schema
                        .validate(&encode(cursor.state())?)
                        .map_err(|e| invalid(format!("Merged state schema violation: {e}")))?;
                }
                if !cursor.is_complete() && cursor.step >= self.graph.max_steps {
                    return Err(GraphError::StepLimitExceeded(self.graph.max_steps));
                }
                if instance
                    .activation_count
                    .saturating_add(cursor.frontier.len())
                    > self.options.max_activations
                {
                    return Err(invalid("Graph activation limit exceeded"));
                }
                Ok(())
            });
            let (status, next, error) = match &result {
                Ok(()) => (
                    if cursor.is_complete() {
                        "succeeded"
                    } else {
                        "running"
                    },
                    self.activations(&cursor, self.clock.now())?,
                    None,
                ),
                Err(error) => ("failed", Vec::new(), Some(error.to_string())),
            };
            let reply = self
                .store
                .apply(
                    id,
                    StoreCommand::Advance {
                        expected_revision: instance.revision,
                        checkpoint: encode(&cursor)?,
                        next,
                        status: status.into(),
                        error,
                        now_ms: self.clock.now(),
                    },
                )
                .await?;
            if reply.changed {
                result?;
            }
        }
    }

    fn attempt_paths(&self, key: &AttemptKey) -> (Option<PathBuf>, Option<PathBuf>) {
        let base = self.options.workspace_root.as_ref().map(|root| {
            root.join(&key.instance_id)
                .join(&key.activation_id)
                .join(format!("{}-{}", key.number, key.token))
        });
        (
            base.as_ref().map(|p| p.join("work")),
            base.map(|p| p.join("artifacts")),
        )
    }

    async fn verify_accepted(&self, instance: &InstanceRecord) -> Result<(), GraphError> {
        let mut accepted = Vec::new();
        for activation in instance.activations.values() {
            for attempt in &activation.attempts {
                if let Some(output) = &attempt.output {
                    accepted.push((
                        output.clone(),
                        attempt.receipts.clone(),
                        self.attempt_paths(&attempt.key).1.unwrap_or_default(),
                    ));
                }
            }
        }
        if accepted.is_empty() {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || {
            for (output, receipts, root) in accepted {
                let result: TaskResult<S> = decode(output)?;
                let candidate = crate::graph::state_graph::candidate_value(&result)?;
                for receipt in receipts {
                    receipt.verify(&candidate, &root)?;
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| invalid(e.to_string()))?
    }

    fn run_activation<'a>(
        &'a self,
        id: &'a str,
        task: ScheduledTask<S>,
    ) -> futures::future::BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async move {
            let handler = self
                .graph
                .nodes
                .get(&task.node)
                .ok_or_else(|| GraphError::NodeNotFound(task.node.clone()))?;
            let mut changes = self.store.subscribe();
            loop {
                let instance = self.store.get(id).await?;
                let activation = &instance.activations[&task.id];
                if matches!(
                    activation.status.as_str(),
                    "accepted" | "failed" | "cleanup_required"
                ) {
                    return Ok(());
                }
                if activation.status == "running" {
                    tokio::select! { _=changes.changed()=>{}, _=tokio::time::sleep(Duration::from_millis(self.options.lease_ms/3))=>{
                        self.store.apply(id,StoreCommand::RecoverExpired {now_ms:self.clock.now()}).await?;
                    }}
                    continue;
                }
                let total_deadline = min_deadline(
                    instance.deadline_ms,
                    activation
                        .policy
                        .total_timeout_ms
                        .map(|ms| add_ms(activation.created_ms, ms)),
                );
                if activation.available_at_ms > self.clock.now() && !self.cancel.is_cancelled() {
                    tokio::select! { _=self.cancel.cancelled()=>{}, _=self.sleep_until(min_deadline(Some(activation.available_at_ms),total_deadline))=>{} }
                }
                let mut resources = handler.policy.resources.clone();
                if handler.subgraph.is_none()
                    && self
                        .admission
                        .state
                        .lock()
                        .unwrap()
                        .capacities
                        .contains_key("worker")
                {
                    resources.push("worker".into());
                }
                let mut grant = None;
                if handler.subgraph.is_none() && !self.cancel.is_cancelled() {
                    tokio::select! { biased;
                        _=self.cancel.cancelled()=>{},
                        _=self.sleep_until(total_deadline)=>{},
                        permit=self.admission.acquire(resources)=>{grant=Some(permit);}
                    }
                }
                let now = self.clock.now();
                if self.cancel.is_cancelled()
                    || total_deadline.is_some_and(|deadline| now >= deadline)
                {
                    drop(grant);
                    let error = if self.cancel.is_cancelled() {
                        NodeError::new("CANCELLED", "Graph cancelled before attempt", false)
                    } else {
                        NodeError::new(
                            "TIMEOUT",
                            "Total node or graph deadline exceeded before attempt",
                            false,
                        )
                    };
                    self.store
                        .apply(
                            id,
                            StoreCommand::StopWaiting {
                                activation_id: task.id.clone(),
                                error,
                                now_ms: now,
                            },
                        )
                        .await?;
                    continue;
                }
                let reply = self
                    .store
                    .apply(
                        id,
                        StoreCommand::Claim {
                            activation_id: task.id.clone(),
                            now_ms: now,
                            lease_until_ms: add_ms(now, self.options.lease_ms),
                        },
                    )
                    .await?;
                let Some(key) = reply.claimed else {
                    drop(grant);
                    continue;
                };
                let (work_dir, output_dir) = self.attempt_paths(&key);
                if let Some(work) = &work_dir {
                    tokio::fs::create_dir_all(work)
                        .await
                        .map_err(|e| invalid(e.to_string()))?;
                }
                let (sender, mut receiver) = mpsc::channel(128);
                let previous = activation.attempts.last().map(|attempt| {
                    bounded_feedback(AttemptFeedback {
                        error: attempt.error.clone(),
                        candidate: attempt.candidate.clone(),
                    })
                });
                let deadline = min_deadline(
                    total_deadline,
                    handler.policy.attempt_timeout_ms.map(|ms| add_ms(now, ms)),
                );
                let context = NodeContext {
                    instance_id: id.into(),
                    activation_id: task.id.clone(),
                    attempt: key.number,
                    work_dir,
                    output_dir,
                    cancel: self.cancel.child_token(),
                    deadline_ms: deadline,
                    previous,
                    config: handler.config.clone(),
                    observations: Some(sender),
                };
                let work = async {
                    if let Some(subgraph) = &handler.subgraph {
                        let mut child = GraphRuntime::new((**subgraph).clone())
                            .with_store(if self.store.retains_history() {
                                self.store.clone()
                            } else {
                                Arc::new(MemoryStore::transient())
                            })
                            .with_options(RuntimeOptions {
                                timeout_ms: deadline
                                    .map(|ms| ms.saturating_sub(self.clock.now()).max(0) as u64),
                                ..self.options.clone()
                            })
                            .with_admission(self.admission.clone())
                            .with_cancellation(context.cancel.clone());
                        child.clock = self.clock.clone();
                        child.depth = self.depth + 1;
                        let child_id = uuid::Uuid::new_v4().to_string();
                        let value = Box::pin(child.run(&child_id, task.input.clone())).await?;
                        Ok::<_, GraphError>(TaskResult::Subgraph(value))
                    } else {
                        Ok(TaskResult::Node(
                            (handler.handler)(task.input.clone(), context.clone()).await,
                        ))
                    }
                };
                let mut fatal = None;
                let raw = match self
                    .await_operation(
                        work,
                        &key,
                        &mut receiver,
                        if handler.subgraph.is_some() {
                            None
                        } else {
                            deadline
                        },
                        handler.subgraph.is_none(),
                    )
                    .await
                {
                    Ok(Ok(value)) => Ok(value),
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        fatal = Some(error);
                        Err(NodeError::new("SUBGRAPH_FAILED", message, false))
                    }
                    Err(error) => Err(error),
                };
                let candidate = raw
                    .as_ref()
                    .ok()
                    .and_then(|result| crate::graph::state_graph::candidate_value(result).ok());
                if raw.is_err() || matches!(&raw, Ok(TaskResult::Node(NodeResult::Fail(_)))) {
                    context.cancel.cancel();
                }
                let cleanup = if let Some(cleanup) = &handler.cleanup {
                    self.await_operation(
                        cleanup(context.clone()),
                        &key,
                        &mut receiver,
                        Some(add_ms(self.clock.now(), handler.policy.cleanup_timeout_ms)),
                        false,
                    )
                    .await
                    .and_then(|value| value)
                } else {
                    Ok(())
                };
                let mut cleanup_required = cleanup.is_err();
                let (result, receipts) = match (raw, cleanup) {
                    (_, Err(error)) => (
                        Err(NodeError::new("CLEANUP_REQUIRED", error.message, false)),
                        Vec::new(),
                    ),
                    (Err(error), _) => (Err(error), Vec::new()),
                    (Ok(TaskResult::Node(NodeResult::Fail(error))), _) => (Err(error), Vec::new()),
                    (Ok(result), _) => {
                        let mut validation = Box::pin(handler.validate(&result, &context));
                        let validated = match self
                            .await_operation(
                                validation.as_mut(),
                                &key,
                                &mut receiver,
                                deadline,
                                true,
                            )
                            .await
                        {
                            Ok(value) => value,
                            Err(error) => {
                                context.cancel.cancel();
                                if self
                                    .await_operation(
                                        validation.as_mut(),
                                        &key,
                                        &mut receiver,
                                        Some(add_ms(
                                            self.clock.now(),
                                            handler.policy.cleanup_timeout_ms,
                                        )),
                                        false,
                                    )
                                    .await
                                    .is_err()
                                {
                                    cleanup_required = true;
                                }
                                Err(error)
                            }
                        };
                        drop(validation);
                        match validated {
                            Ok(receipts) => (Ok(result), receipts),
                            Err(error) => (Err(error), Vec::new()),
                        }
                    }
                };
                context.cancel.cancel();
                if cleanup_required && let Some(grant) = &mut grant {
                    grant.quarantined = true;
                }
                receiver.close();
                while let Some((id, data)) = receiver.recv().await {
                    self.store
                        .apply(
                            &key.instance_id,
                            StoreCommand::Observe {
                                key: key.clone(),
                                now_ms: self.clock.now(),
                                id,
                                data,
                            },
                        )
                        .await?;
                }
                drop(grant);
                let now = self.clock.now();
                let (output, error) = match result {
                    Ok(output) => (Some(encode(&output)?), None),
                    Err(error) => (None, Some(error)),
                };
                let retry_at_ms = if !cleanup_required
                    && !self.cancel.is_cancelled()
                    && key.number < handler.policy.max_attempts
                    && error.as_ref().is_some_and(|e| e.retryable)
                {
                    let backoff = handler
                        .policy
                        .backoff_ms
                        .saturating_mul(1_u64.checked_shl(key.number - 1).unwrap_or(u64::MAX))
                        .min(handler.policy.max_backoff_ms);
                    let next = add_ms(now, backoff);
                    if total_deadline.is_none_or(|end| next < end) {
                        Some(next)
                    } else {
                        None
                    }
                } else {
                    None
                };
                self.store
                    .apply(
                        id,
                        StoreCommand::Settle {
                            key,
                            now_ms: now,
                            result: Settlement {
                                output,
                                candidate,
                                receipts,
                                error,
                                retry_at_ms,
                                cleanup_required,
                            },
                        },
                    )
                    .await?;
                if let Some(error) = fatal {
                    return Err(error);
                }
            }
        })
    }

    async fn sleep_until(&self, deadline: Option<i64>) {
        if let Some(deadline) = deadline {
            tokio::time::sleep(Duration::from_millis(
                deadline.saturating_sub(self.clock.now()).max(0) as u64,
            ))
            .await;
        } else {
            std::future::pending::<()>().await;
        }
    }

    async fn await_operation<T>(
        &self,
        future: impl Future<Output = T> + Send,
        key: &AttemptKey,
        receiver: &mut mpsc::Receiver<(String, Value)>,
        deadline: Option<i64>,
        interruptible: bool,
    ) -> Result<T, NodeError> {
        tokio::pin!(future);
        let mut heartbeat = tokio::time::interval(Duration::from_millis(self.options.lease_ms / 3));
        loop {
            tokio::select! { biased;
                _=self.cancel.cancelled(), if interruptible=>return Err(NodeError::new("CANCELLED","Graph cancelled",false)),
                _=self.sleep_until(deadline)=>return Err(NodeError::new("TIMEOUT","Attempt or graph deadline exceeded",true)),
                event=receiver.recv()=>{ if let Some((id,data))=event && let Err(error)=self.store.apply(&key.instance_id,StoreCommand::Observe {key:key.clone(),now_ms:self.clock.now(),id,data}).await {
                    if interruptible {return Err(NodeError::new("STORE_ERROR",error.to_string(),false));}
                    tracing::warn!(instance=%key.instance_id,activation=%key.activation_id,%error,"Cleanup observation was not persisted");
                } },
                _=heartbeat.tick()=>{ let now=self.clock.now(); if let Err(error)=self.store.apply(&key.instance_id,StoreCommand::Renew {key:key.clone(),now_ms:now,lease_until_ms:add_ms(now,self.options.lease_ms)}).await {
                    if interruptible {return Err(NodeError::new("LEASE_LOST",error.to_string(),false));}
                    // Losing a data fence must not abort owned-resource cleanup.
                    tracing::warn!(instance=%key.instance_id,activation=%key.activation_id,%error,"Lease lost while draining owned work");
                } },
                value=&mut future=>return Ok(value),
            }
        }
    }
}

pub(crate) fn encode(value: &impl Serialize) -> Result<Value, GraphError> {
    serde_json::to_value(value).map_err(|e| invalid(e.to_string()))
}
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, GraphError> {
    serde_json::from_value(value).map_err(|e| invalid(e.to_string()))
}
fn add_ms(now: i64, milliseconds: u64) -> i64 {
    now.saturating_add(milliseconds.min(i64::MAX as u64) as i64)
}
fn min_deadline(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn bounded_feedback(mut feedback: AttemptFeedback) -> AttemptFeedback {
    if let Some(error) = &mut feedback.error {
        for (text, limit) in [(&mut error.code, 128), (&mut error.message, 4096)] {
            if text.len() > limit {
                let end = text
                    .char_indices()
                    .map(|(index, _)| index)
                    .take_while(|index| *index <= limit)
                    .last()
                    .unwrap_or(0);
                text.truncate(end);
            }
        }
    }
    if let Some(candidate) = &feedback.candidate
        && serde_json::to_vec(candidate).is_ok_and(|bytes| bytes.len() > 16384)
    {
        feedback.candidate = Some(
            serde_json::json!({"omitted":true,"sha256":crate::validation::digest_json(candidate).ok()}),
        );
    }
    feedback
}
