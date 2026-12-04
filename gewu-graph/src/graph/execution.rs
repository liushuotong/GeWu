//! Serializable BSP cursor and the single deterministic advancement kernel.

use super::state_graph::{CompiledGraph, ExecutionEvent, GraphError, GraphSend, NodeResult};
use crate::{END, State};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "S: State")]
pub(crate) struct ScheduledTask<S: State> {
    pub id: String,
    pub node: String,
    pub input: S,
    pub path: Vec<usize>,
    #[serde(default)]
    pub origin: Option<SendOrigin>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendOrigin {
    pub parent_activation_id: String,
    pub ordinal: usize,
    pub input_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "S: State")]
pub(crate) enum TaskResult<S: State> {
    Node(NodeResult<S>),
    Subgraph(S),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "S: State")]
pub(crate) struct TaskOutcome<S: State> {
    pub task: ScheduledTask<S>,
    pub result: TaskResult<S>,
}

/// A checkpoint of state, activations, accepted results and waiting-edge arrivals.
/// Durable callers must bind it to a matching plan before executing it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound = "S: State")]
pub struct ExecutionState<S: State> {
    pub(crate) state: S,
    pub(crate) frontier: Vec<ScheduledTask<S>>,
    pub(crate) accepted: BTreeMap<String, TaskOutcome<S>>,
    pub(crate) barrier_arrivals: Vec<HashSet<String>>,
    pub(crate) step: usize,
}

impl<S: State + 'static> ExecutionState<S> {
    pub fn new(graph: &CompiledGraph<S>, input: S) -> Result<Self, GraphError> {
        let entry = graph.entry_point.clone().ok_or(GraphError::NoEntryPoint)?;
        Ok(Self {
            frontier: vec![ScheduledTask {
                id: uuid::Uuid::new_v4().to_string(),
                node: entry,
                input: input.clone(),
                path: vec![0],
                origin: None,
            }],
            state: input,
            accepted: BTreeMap::new(),
            barrier_arrivals: vec![HashSet::new(); graph.waiting_edges.len()],
            step: 0,
        })
    }

    pub fn state(&self) -> &S {
        &self.state
    }

    pub fn is_complete(&self) -> bool {
        self.frontier.is_empty()
    }

    pub(crate) fn pending(&self, max_steps: usize) -> Result<Vec<ScheduledTask<S>>, GraphError> {
        if !self.is_complete() && self.step >= max_steps {
            return Err(GraphError::StepLimitExceeded(max_steps));
        }
        let mut tasks: Vec<_> = self
            .frontier
            .iter()
            .filter(|task| !self.accepted.contains_key(&task.id))
            .cloned()
            .collect();
        tasks.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.node.cmp(&b.node)));
        Ok(tasks)
    }

    pub(crate) fn record(&mut self, outcome: TaskOutcome<S>) {
        self.accepted.insert(outcome.task.id.clone(), outcome);
    }

    pub(crate) fn advance(
        &mut self,
        graph: &CompiledGraph<S>,
        mut emit: impl FnMut(ExecutionEvent<S>),
    ) -> Result<(), GraphError> {
        if self.accepted.len() != self.frontier.len() {
            return Err(GraphError::ExecutionError(
                "Superstep is not settled".into(),
            ));
        }
        let mut outcomes: Vec<_> = self.accepted.values().cloned().collect();
        outcomes.sort_by(|a, b| {
            a.task
                .path
                .cmp(&b.task.path)
                .then_with(|| a.task.node.cmp(&b.task.node))
        });
        let mut updates = Vec::new();
        let mut branches = Vec::new();
        let mut completed = Vec::new();
        let mut failures = Vec::new();
        for outcome in outcomes {
            let task = outcome.task;
            match outcome.result {
                TaskResult::Node(NodeResult::Partial(update)) => {
                    let local_state = task.input.merge(update.clone());
                    emit(ExecutionEvent::Update {
                        node: task.node.clone(),
                        update: update.clone(),
                    });
                    emit(ExecutionEvent::TaskEnd {
                        id: task.id.clone(),
                        name: task.node.clone(),
                        result: update.clone(),
                    });
                    updates.push(update);
                    completed.push((task, local_state, None));
                }
                TaskResult::Node(NodeResult::Send(sends)) => {
                    emit(ExecutionEvent::TaskEnd {
                        id: task.id.clone(),
                        name: task.node.clone(),
                        result: S::Partial::default(),
                    });
                    completed.push((task.clone(), task.input, Some(sends)));
                }
                TaskResult::Node(NodeResult::Custom(data)) => {
                    emit(ExecutionEvent::Custom {
                        node: task.node.clone(),
                        data,
                    });
                    emit(ExecutionEvent::TaskEnd {
                        id: task.id.clone(),
                        name: task.node.clone(),
                        result: S::Partial::default(),
                    });
                    completed.push((task.clone(), task.input, None));
                }
                TaskResult::Subgraph(branch) => {
                    emit(ExecutionEvent::TaskEnd {
                        id: task.id.clone(),
                        name: task.node.clone(),
                        result: S::Partial::default(),
                    });
                    branches.push(branch.clone());
                    completed.push((task, branch, None));
                }
                TaskResult::Node(NodeResult::Fail(error)) => {
                    emit(ExecutionEvent::TaskFailed {
                        id: task.id.clone(),
                        name: task.node.clone(),
                        error: error.clone(),
                    });
                    failures.push((task.node, error));
                }
            }
        }
        if let Some((node, error)) = failures.into_iter().next() {
            return Err(GraphError::NodeFailed {
                node,
                code: error.code,
                message: error.message,
                retryable: error.retryable,
            });
        }
        self.state = self.state.merge_many(updates);
        for branch in branches {
            self.state = self.state.merge_branch(branch);
        }
        emit(ExecutionEvent::Value(self.state.clone()));

        let mut push_tasks = Vec::new();
        let mut pull_targets = BTreeMap::<String, Vec<usize>>::new();
        for (task, local_state, sends) in completed {
            if let Some(sends) = sends {
                for (index, GraphSend(target, input)) in sends.into_iter().enumerate() {
                    if !graph.nodes.contains_key(&target) {
                        return Err(GraphError::NodeNotFound(target));
                    }
                    let mut path = task.path.clone();
                    path.push(index);
                    push_tasks.push(ScheduledTask {
                        id: format!(
                            "send-{}",
                            crate::validation::digest_json(&serde_json::json!([task.id, index]))?
                        ),
                        node: target,
                        origin: Some(SendOrigin {
                            parent_activation_id: task.id.clone(),
                            ordinal: index,
                            input_sha256: crate::validation::digest_json(
                                &serde_json::to_value(&input)
                                    .map_err(|e| GraphError::ExecutionError(e.to_string()))?,
                            )?,
                        }),
                        input,
                        path,
                    });
                }
                continue;
            }
            for (index, target) in graph
                .get_outgoing_edges(&task.node, &local_state)
                .into_iter()
                .enumerate()
            {
                if target == END || target.is_empty() {
                    continue;
                }
                let mut path = task.path.clone();
                path.push(index);
                pull_targets.entry(target).or_insert(path);
            }
            for (index, edge) in graph.waiting_edges.iter().enumerate() {
                if edge.sources.contains(&task.node) {
                    self.barrier_arrivals[index].insert(task.node.clone());
                    if self.barrier_arrivals[index] == edge.sources {
                        pull_targets
                            .entry(edge.target.clone())
                            .or_insert_with(|| task.path.clone());
                        self.barrier_arrivals[index].clear();
                    }
                }
            }
        }
        self.frontier = pull_targets
            .into_iter()
            .map(|(node, path)| ScheduledTask {
                id: uuid::Uuid::new_v4().to_string(),
                node,
                input: self.state.clone(),
                path,
                origin: None,
            })
            .collect();
        self.frontier.extend(push_tasks);
        self.accepted.clear();
        self.step += 1;
        Ok(())
    }
}
