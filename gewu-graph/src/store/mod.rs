//! Atomic execution commands shared by memory and optional durable stores.

pub mod exports;
pub mod memory;
mod resources;
#[cfg(feature = "sqlite")]
pub mod sqlite;

use crate::{
    GraphError, NodeError,
    runtime::{NodePolicy, RuntimeOptions},
    validation::{ValidationReceipt, digest_json, invalid},
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::watch;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceRecord {
    pub id: String,
    pub binding: Option<String>,
    pub manifest: Option<Value>,
    pub revision: u64,
    pub checkpoint: Value,
    pub status: String,
    pub created_ms: i64,
    pub deadline_ms: Option<i64>,
    pub options: RuntimeOptions,
    #[serde(default)]
    pub parent: Option<ChildInvocation>,
    #[serde(default)]
    pub reservations: BTreeMap<String, String>,
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub invocation: crate::runtime::InvocationContext,
    pub error: Option<String>,
    pub activations: BTreeMap<String, ActivationRecord>,
    pub activation_count: usize,
    pub frontier: Vec<String>,
    pub events: Vec<RuntimeEvent>,
    pub event_seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivationRecord {
    pub id: String,
    pub node: String,
    pub task: Value,
    pub policy: NodePolicy,
    pub validators_required: usize,
    pub created_ms: i64,
    pub available_at_ms: i64,
    pub status: String,
    pub attempts: Vec<AttemptRecord>,
    pub error: Option<NodeError>,
    pub resources: BTreeMap<String, usize>,
    #[serde(default)]
    pub child: Option<ChildInvocation>,
    #[serde(default)]
    pub exports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildInvocation {
    pub parent_instance_id: String,
    pub parent_activation_id: String,
    pub slot: String,
    pub child_instance_id: String,
    pub binding: Option<String>,
    pub input_sha256: String,
}

pub fn child_instance_id(
    instance: &str,
    activation: &str,
    slot: &str,
) -> Result<String, GraphError> {
    if slot.is_empty()
        || slot.len() > 128
        || !slot
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(invalid("Invalid child invocation slot"));
    }
    Ok(format!(
        "child-{}",
        digest_json(&json!([instance, activation, slot]))?
    ))
}

impl ChildInvocation {
    pub(crate) fn for_child(
        parent: &AttemptKey,
        slot: &str,
        child: &InstanceRecord,
    ) -> Result<Self, GraphError> {
        if child.id != child_instance_id(&parent.instance_id, &parent.activation_id, slot)? {
            return Err(invalid("Child identity does not match its origin"));
        }
        let input = child
            .checkpoint
            .get("state")
            .ok_or_else(|| invalid("Missing child input checkpoint"))?;
        Ok(Self {
            parent_instance_id: parent.instance_id.clone(),
            parent_activation_id: parent.activation_id.clone(),
            slot: slot.into(),
            child_instance_id: child.id.clone(),
            binding: child.binding.clone(),
            input_sha256: digest_json(input)?,
        })
    }

    pub(crate) fn inherit(&self, parent: &InstanceRecord, child: &mut InstanceRecord) {
        child.parent = Some(self.clone());
        child.reservations = parent.reservations.clone();
        child.cancel_requested = parent.cancel_requested;
        child.invocation = parent.invocation.clone();
        for key in &parent.activations[&self.parent_activation_id]
            .policy
            .reservations
        {
            child
                .reservations
                .entry(key.clone())
                .or_insert_with(|| child.id.clone());
        }
        for activation in child.activations.values_mut() {
            activation
                .resources
                .retain(|key, _| !child.reservations.contains_key(key));
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptRecord {
    pub key: AttemptKey,
    pub status: String,
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub lease_until_ms: i64,
    pub output: Option<Value>,
    pub candidate: Option<Value>,
    pub receipts: Vec<ValidationReceipt>,
    pub error: Option<NodeError>,
    pub settlement_hash: Option<String>,
    pub cleanup: Option<CleanupRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupKey {
    pub attempt: AttemptKey,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupRecord {
    pub key: CleanupKey,
    pub lease_until_ms: i64,
    pub error: Option<NodeError>,
    pub result_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptKey {
    pub instance_id: String,
    pub activation_id: String,
    pub number: u32,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEvent {
    pub seq: u64,
    pub id: String,
    pub kind: String,
    pub activation_id: String,
    pub node: String,
    pub attempt: u32,
    pub at_ms: i64,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settlement {
    pub output: Option<Value>,
    pub candidate: Option<Value>,
    pub receipts: Vec<ValidationReceipt>,
    pub error: Option<NodeError>,
    pub retry_at_ms: Option<i64>,
    pub cleanup_required: bool,
}

#[derive(Debug, Clone)]
pub enum StoreCommand {
    Claim {
        activation_id: String,
        now_ms: i64,
        lease_until_ms: i64,
        /// Execution deadline from admission; queue time is not charged.
        deadline_ms: Option<i64>,
    },
    Renew {
        key: AttemptKey,
        now_ms: i64,
        lease_until_ms: i64,
    },
    Settle {
        key: AttemptKey,
        now_ms: i64,
        result: Settlement,
    },
    Advance {
        expected_revision: u64,
        checkpoint: Value,
        next: Vec<ActivationRecord>,
        status: String,
        error: Option<String>,
        now_ms: i64,
    },
    Observe {
        key: AttemptKey,
        now_ms: i64,
        id: String,
        data: Value,
    },
    RecoverExpired {
        now_ms: i64,
    },
    StopWaiting {
        activation_id: String,
        error: NodeError,
        now_ms: i64,
    },
    ClaimCleanup {
        key: AttemptKey,
        now_ms: i64,
        lease_until_ms: i64,
    },
    RenewCleanup {
        key: CleanupKey,
        now_ms: i64,
        lease_until_ms: i64,
    },
    FinishCleanup {
        key: CleanupKey,
        now_ms: i64,
        error: Option<NodeError>,
        retry: bool,
    },
    SuspendChild {
        key: AttemptKey,
        child: ChildInvocation,
        now_ms: i64,
    },
    ReattachChild {
        activation_id: String,
        now_ms: i64,
        lease_until_ms: i64,
    },
    RequestCancel {
        now_ms: i64,
    },
    BindExport {
        activation_id: String,
        subscription_id: String,
        now_ms: i64,
    },
}

#[derive(Debug, Clone)]
pub struct StoreReply {
    pub changed: bool,
    pub claimed: Option<AttemptKey>,
    pub cleanup_claim: Option<CleanupKey>,
    pub instance: InstanceRecord,
}

#[async_trait]
pub trait GraphStore: Send + Sync {
    fn is_durable(&self) -> bool;
    fn retains_history(&self) -> bool {
        true
    }
    fn subscribe(&self) -> watch::Receiver<u64>;
    async fn create(&self, instance: InstanceRecord) -> Result<(), GraphError>;
    async fn get(&self, id: &str) -> Result<InstanceRecord, GraphError>;
    /// Live frontier and latest attempts; historical ledger reads use `get`.
    async fn snapshot(&self, id: &str) -> Result<InstanceRecord, GraphError> {
        self.get(id).await
    }
    async fn ensure_child(
        &self,
        _parent: &AttemptKey,
        _slot: &str,
        _child: InstanceRecord,
        _now_ms: i64,
    ) -> Result<ChildInvocation, GraphError> {
        Err(invalid(
            "This graph store does not support child invocations",
        ))
    }
    async fn cancel_scope(&self, id: &str, now_ms: i64) -> Result<(), GraphError> {
        self.apply(id, StoreCommand::RequestCancel { now_ms })
            .await?;
        Ok(())
    }
    async fn subscribe_export(
        &self,
        _request: exports::ExportRequest,
    ) -> Result<exports::ExportSubscription, GraphError> {
        Err(invalid("This graph store does not support exports"))
    }
    async fn exports_for(
        &self,
        _instance: &str,
        _activation: &str,
    ) -> Result<Vec<exports::ExportSubscription>, GraphError> {
        Ok(Vec::new())
    }
    async fn apply(&self, id: &str, command: StoreCommand) -> Result<StoreReply, GraphError>;
}

impl InstanceRecord {
    pub(crate) fn validate_new(&self) -> Result<(), GraphError> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return Err(invalid("Invalid graph instance ID"));
        }
        if self.revision != 0
            || self.status != "running"
            || self.frontier.len() != self.activations.len()
            || self.activation_count != self.activations.len()
            || self
                .frontier
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                != self.frontier.len()
            || self.event_seq != 0
            || !self.events.is_empty()
            || self
                .frontier
                .iter()
                .any(|id| !self.activations.contains_key(id))
        {
            return Err(invalid("Invalid initial execution record"));
        }
        if let (Some(binding), Some(manifest)) = (&self.binding, &self.manifest) {
            if digest_json(manifest)? != *binding {
                return Err(invalid("Bound manifest digest mismatch"));
            }
        } else if self.binding.is_some() || self.manifest.is_some() {
            return Err(invalid("Incomplete bound manifest"));
        }
        for (id, activation) in &self.activations {
            if id != &activation.id {
                return Err(invalid("Activation identity mismatch"));
            }
            activation.validate_new()?;
        }
        Ok(())
    }

    fn event(&mut self, key: &AttemptKey, kind: &str, at_ms: i64, data: Value) {
        let node = self.activations[&key.activation_id].node.clone();
        self.event_seq += 1;
        self.events.push(RuntimeEvent {
            seq: self.event_seq,
            id: uuid::Uuid::new_v4().to_string(),
            kind: kind.into(),
            activation_id: key.activation_id.clone(),
            node,
            attempt: key.number,
            at_ms,
            data,
        });
    }

    fn current(&mut self, key: &AttemptKey) -> Result<&mut AttemptRecord, GraphError> {
        if key.instance_id != self.id {
            return Err(invalid("Attempt instance mismatch"));
        }
        let attempt = self
            .activations
            .get_mut(&key.activation_id)
            .and_then(|a| a.attempts.last_mut())
            .ok_or_else(|| invalid("Attempt not found"))?;
        if attempt.key != *key {
            return Err(invalid("Stale attempt fence"));
        }
        Ok(attempt)
    }

    pub(crate) fn transition(
        &mut self,
        command: StoreCommand,
    ) -> Result<(bool, Option<AttemptKey>, Option<CleanupKey>), GraphError> {
        let mut claimed = None;
        let mut cleanup_claim = None;
        match command {
            StoreCommand::Claim {
                activation_id,
                now_ms,
                lease_until_ms,
                deadline_ms,
            } => {
                if self.status != "running" || !self.frontier.contains(&activation_id) {
                    return Ok((false, None, None));
                }
                let activation = self
                    .activations
                    .get_mut(&activation_id)
                    .ok_or_else(|| invalid("Activation not found"))?;
                if !matches!(activation.status.as_str(), "ready" | "retry_wait")
                    || activation.available_at_ms > now_ms
                {
                    return Ok((false, None, None));
                }
                if self.cancel_requested
                    || self.deadline_ms.is_some_and(|end| now_ms >= end)
                    || deadline_ms.is_some_and(|end| now_ms >= end)
                {
                    return Err(invalid("Frozen graph/node deadline exhausted"));
                }
                let previous = activation.attempts.last().map_or(0, |a| a.key.number);
                if previous >= activation.policy.max_attempts || lease_until_ms <= now_ms {
                    return Err(invalid("Invalid attempt budget or lease"));
                }
                let key = AttemptKey {
                    instance_id: self.id.clone(),
                    activation_id,
                    number: previous + 1,
                    token: uuid::Uuid::new_v4().to_string(),
                };
                activation.status = "running".into();
                activation.error = None;
                activation.attempts.push(AttemptRecord {
                    key: key.clone(),
                    status: "running".into(),
                    started_ms: now_ms,
                    ended_ms: None,
                    lease_until_ms,
                    output: None,
                    candidate: None,
                    receipts: Vec::new(),
                    error: None,
                    settlement_hash: None,
                    cleanup: None,
                });
                self.event(&key, "attempt_started", now_ms, Value::Null);
                claimed = Some(key);
            }
            StoreCommand::Renew {
                key,
                now_ms,
                lease_until_ms,
            } => {
                let attempt = self.current(&key)?;
                if attempt.status != "running"
                    || attempt.lease_until_ms <= now_ms
                    || lease_until_ms <= now_ms
                {
                    return Err(invalid("Expired attempt lease"));
                }
                attempt.lease_until_ms = lease_until_ms;
            }
            StoreCommand::Settle {
                key,
                now_ms,
                result,
            } => {
                let hash = digest_json(
                    &serde_json::to_value(&result).map_err(|e| invalid(e.to_string()))?,
                )?;
                let attempt = self.current(&key)?;
                if attempt.settlement_hash.as_ref() == Some(&hash) {
                    return Ok((false, None, None));
                }
                if attempt.status != "running" || attempt.lease_until_ms <= now_ms {
                    return Err(invalid("Stale or already settled attempt"));
                }
                if result.output.is_some() == result.error.is_some()
                    || (result.cleanup_required && result.error.is_none())
                {
                    return Err(invalid("Invalid attempt settlement"));
                }
                let activation = self.activations.get_mut(&key.activation_id).unwrap();
                if result.output.is_some()
                    && result.receipts.len() != activation.validators_required
                {
                    return Err(invalid("Missing output validation receipts"));
                }
                if result.retry_at_ms.is_some()
                    && (result.cleanup_required
                        || self.cancel_requested
                        || result.error.as_ref().is_none_or(|e| !e.retryable)
                        || key.number >= activation.policy.max_attempts)
                {
                    return Err(invalid("Invalid retry transition"));
                }
                if let Some(next) = result.retry_at_ms
                    && (next < activation.policy.retry_at(key.number, now_ms)
                        || self.deadline_ms.is_some_and(|end| next >= end)
                        || activation.policy.total_timeout_ms.is_some_and(|ms| {
                            next >= activation
                                .created_ms
                                .saturating_add(ms.min(i64::MAX as u64) as i64)
                        }))
                {
                    return Err(invalid("Retry exceeds frozen timing policy"));
                }
                let status = if result.cleanup_required {
                    "cleanup_required"
                } else if result.output.is_some() {
                    "accepted"
                } else {
                    "failed"
                };
                let attempt = activation.attempts.last_mut().unwrap();
                attempt.status = status.into();
                attempt.ended_ms = Some(now_ms);
                attempt.output = result.output;
                attempt.candidate = result.candidate;
                attempt.receipts = result.receipts;
                attempt.error = result.error.clone();
                attempt.settlement_hash = Some(hash);
                activation.error = result.error;
                activation.status = if result.retry_at_ms.is_some() {
                    "retry_wait"
                } else {
                    status
                }
                .into();
                if let Some(next) = result.retry_at_ms {
                    activation.available_at_ms = next;
                }
                self.event(
                    &key,
                    if result.retry_at_ms.is_some() {
                        "retry_scheduled"
                    } else {
                        status
                    },
                    now_ms,
                    json!({"available_at_ms":result.retry_at_ms}),
                );
            }
            StoreCommand::Advance {
                expected_revision,
                checkpoint,
                next,
                status,
                error,
                now_ms,
            } => {
                if self.revision != expected_revision {
                    return Ok((false, None, None));
                }
                if self.status != "running"
                    || !self.frontier.iter().all(|id| {
                        matches!(self.activations[id].status.as_str(), "accepted" | "failed")
                    })
                {
                    return Err(invalid("Superstep has unsettled activations"));
                }
                if next.iter().any(|a| self.activations.contains_key(&a.id))
                    || next
                        .iter()
                        .map(|a| &a.id)
                        .collect::<std::collections::HashSet<_>>()
                        .len()
                        != next.len()
                {
                    return Err(invalid("Duplicate successor activation"));
                }
                if !matches!(status.as_str(), "running" | "succeeded" | "failed")
                    || (status != "running" && !next.is_empty())
                {
                    return Err(invalid("Invalid graph terminal transition"));
                }
                for activation in &next {
                    activation.validate_new()?;
                }
                self.activation_count = self.activation_count.saturating_add(next.len());
                self.frontier = next.iter().map(|a| a.id.clone()).collect();
                self.activations
                    .extend(next.into_iter().map(|a| (a.id.clone(), a)));
                self.checkpoint = checkpoint;
                self.status = status;
                self.error = error;
                self.event_seq += 1;
                self.events.push(RuntimeEvent {
                    seq: self.event_seq,
                    id: uuid::Uuid::new_v4().to_string(),
                    kind: "advanced".into(),
                    activation_id: String::new(),
                    node: String::new(),
                    attempt: 0,
                    at_ms: now_ms,
                    data: Value::Null,
                });
            }
            StoreCommand::Observe {
                key,
                now_ms,
                id,
                data,
            } => {
                let attempt = self.current(&key)?;
                if attempt.status != "running" || attempt.lease_until_ms <= now_ms {
                    return Err(invalid("Stale event producer"));
                }
                if id.is_empty()
                    || id.len() > 256
                    || serde_json::to_vec(&data)
                        .map_err(|e| invalid(e.to_string()))?
                        .len()
                        > 65536
                {
                    return Err(invalid("Invalid or oversized runtime observation"));
                }
                let id = format!("{}:{}:{}", key.activation_id, key.number, id);
                if let Some(event) = self.events.iter().find(|event| event.id == id) {
                    if event.activation_id == key.activation_id
                        && event.attempt == key.number
                        && event.data == data
                    {
                        return Ok((false, None, None));
                    }
                    return Err(invalid("Conflicting observation identity"));
                }
                self.event(&key, "observation", now_ms, data);
                self.events.last_mut().unwrap().id = id;
            }
            StoreCommand::RecoverExpired { now_ms } => {
                let mut expired = Vec::new();
                for activation in self.activations.values_mut() {
                    if let Some(attempt) = activation.attempts.last_mut()
                        && attempt.status == "running"
                        && attempt.lease_until_ms <= now_ms
                    {
                        attempt.status = "cleanup_required".into();
                        activation.status = "cleanup_required".into();
                        attempt.error = Some(NodeError::new(
                            "INTERRUPTED",
                            "Worker lease expired; cleanup must be confirmed",
                            true,
                        ));
                        attempt.ended_ms = Some(now_ms);
                        activation.error = attempt.error.clone();
                        expired.push(attempt.key.clone());
                    }
                }
                if expired.is_empty() {
                    return Ok((false, None, None));
                }
                for key in expired {
                    self.event(
                        &key,
                        "cleanup_required",
                        now_ms,
                        json!({"usage":"unknown_after_interruption"}),
                    );
                }
            }
            StoreCommand::StopWaiting {
                activation_id,
                error,
                now_ms,
            } => {
                let activation = self
                    .activations
                    .get_mut(&activation_id)
                    .ok_or_else(|| invalid("Activation not found"))?;
                if !matches!(
                    activation.status.as_str(),
                    "ready" | "retry_wait" | "waiting_export"
                ) {
                    return Ok((false, None, None));
                }
                activation.status = "failed".into();
                activation.error = Some(error.clone());
                let key = AttemptKey {
                    instance_id: self.id.clone(),
                    activation_id,
                    number: 0,
                    token: String::new(),
                };
                self.event(
                    &key,
                    "stopped_before_attempt",
                    now_ms,
                    serde_json::to_value(error).map_err(|e| invalid(e.to_string()))?,
                );
            }
            StoreCommand::ClaimCleanup {
                key,
                now_ms,
                lease_until_ms,
            } => {
                let attempt = self.current(&key)?;
                if attempt.status != "cleanup_required"
                    || attempt
                        .cleanup
                        .as_ref()
                        .is_some_and(|c| c.lease_until_ms > now_ms && c.result_hash.is_none())
                {
                    return Ok((false, None, None));
                }
                if lease_until_ms <= now_ms {
                    return Err(invalid("Invalid cleanup lease"));
                }
                let cleanup = CleanupKey {
                    attempt: key.clone(),
                    token: uuid::Uuid::new_v4().to_string(),
                };
                attempt.cleanup = Some(CleanupRecord {
                    key: cleanup.clone(),
                    lease_until_ms,
                    error: None,
                    result_hash: None,
                });
                self.event(&key, "cleanup_started", now_ms, Value::Null);
                cleanup_claim = Some(cleanup);
            }
            StoreCommand::RenewCleanup {
                key,
                now_ms,
                lease_until_ms,
            } => {
                let attempt = self.current(&key.attempt)?;
                let cleanup = attempt
                    .cleanup
                    .as_mut()
                    .ok_or_else(|| invalid("Cleanup claim not found"))?;
                if cleanup.key != key
                    || attempt.status != "cleanup_required"
                    || cleanup.lease_until_ms <= now_ms
                    || cleanup.result_hash.is_some()
                    || lease_until_ms <= now_ms
                {
                    return Err(invalid("Stale cleanup fence"));
                }
                cleanup.lease_until_ms = lease_until_ms;
            }
            StoreCommand::FinishCleanup {
                key,
                now_ms,
                error,
                retry,
            } => {
                let hash = digest_json(&json!({"error":error,"retry":retry}))?;
                let attempt = self.current(&key.attempt)?;
                let cleanup = attempt
                    .cleanup
                    .as_mut()
                    .ok_or_else(|| invalid("Cleanup claim not found"))?;
                if cleanup.key != key {
                    return Err(invalid("Stale cleanup fence"));
                }
                if cleanup.result_hash.as_ref() == Some(&hash) {
                    return Ok((false, None, None));
                }
                if attempt.status != "cleanup_required"
                    || cleanup.lease_until_ms <= now_ms
                    || cleanup.result_hash.is_some()
                {
                    return Err(invalid("Expired or completed cleanup claim"));
                }
                cleanup.error = error.clone();
                cleanup.result_hash = Some(hash);
                if error.is_none() {
                    attempt.status = "interrupted".into();
                    let activation = self
                        .activations
                        .get_mut(&key.attempt.activation_id)
                        .unwrap();
                    let next = activation.policy.retry_at(key.attempt.number, now_ms);
                    let deadline = activation.policy.total_timeout_ms.map(|ms| {
                        activation
                            .created_ms
                            .saturating_add(ms.min(i64::MAX as u64) as i64)
                    });
                    let retry = retry
                        && !self.cancel_requested
                        && activation
                            .attempts
                            .last()
                            .unwrap()
                            .error
                            .as_ref()
                            .is_some_and(|e| e.retryable)
                        && key.attempt.number < activation.policy.max_attempts
                        && self.deadline_ms.is_none_or(|end| next < end)
                        && deadline.is_none_or(|end| next < end);
                    if activation.child.is_some() {
                        activation.attempts.last_mut().unwrap().status = "waiting_child".into();
                        activation.status = "waiting_child".into();
                    } else {
                        activation.status = if retry { "retry_wait" } else { "failed" }.into();
                    }
                    if retry {
                        activation.available_at_ms = next;
                    }
                }
                self.event(
                    &key.attempt,
                    if error.is_none() {
                        "cleanup_confirmed"
                    } else {
                        "cleanup_failed"
                    },
                    now_ms,
                    serde_json::to_value(error).map_err(|e| invalid(e.to_string()))?,
                );
            }
            StoreCommand::SuspendChild { key, child, now_ms } => {
                self.current(&key)?;
                let activation = self.activations.get(&key.activation_id).unwrap();
                if let Some(existing) = &activation.child {
                    if existing != &child {
                        return Err(invalid("Conflicting child invocation inputs or binding"));
                    }
                    return Ok((false, None, None));
                }
                let attempt = self.current(&key)?;
                if attempt.status != "running" || attempt.lease_until_ms <= now_ms {
                    return Err(invalid("Stale child producer"));
                }
                attempt.status = "waiting_child".into();
                let activation = self.activations.get_mut(&key.activation_id).unwrap();
                activation.status = "waiting_child".into();
                activation.child = Some(child.clone());
                self.event(
                    &key,
                    "child_created",
                    now_ms,
                    serde_json::to_value(child).map_err(|e| invalid(e.to_string()))?,
                );
            }
            StoreCommand::ReattachChild {
                activation_id,
                now_ms,
                lease_until_ms,
            } => {
                let activation = self
                    .activations
                    .get_mut(&activation_id)
                    .ok_or_else(|| invalid("Activation not found"))?;
                if activation.status != "waiting_child" || activation.child.is_none() {
                    return Ok((false, None, None));
                }
                if lease_until_ms <= now_ms {
                    return Err(invalid("Invalid coordinator lease"));
                }
                let attempt = activation
                    .attempts
                    .last_mut()
                    .ok_or_else(|| invalid("Coordinator attempt missing"))?;
                let previous_token = attempt.key.token.clone();
                attempt.key.token = uuid::Uuid::new_v4().to_string();
                attempt.status = "running".into();
                attempt.lease_until_ms = lease_until_ms;
                activation.status = "running".into();
                let key = attempt.key.clone();
                self.event(
                    &key,
                    "coordinator_resumed",
                    now_ms,
                    json!({"previous_token":previous_token}),
                );
                claimed = Some(key);
            }
            StoreCommand::RequestCancel { now_ms } => {
                if self.status != "running" || self.cancel_requested {
                    return Ok((false, None, None));
                }
                self.cancel_requested = true;
                self.event_seq += 1;
                self.events.push(RuntimeEvent {
                    seq: self.event_seq,
                    id: uuid::Uuid::new_v4().to_string(),
                    kind: "cancel_requested".into(),
                    activation_id: String::new(),
                    node: String::new(),
                    attempt: 0,
                    at_ms: now_ms,
                    data: Value::Null,
                });
            }
            StoreCommand::BindExport {
                activation_id,
                subscription_id,
                now_ms,
            } => {
                let activation = self
                    .activations
                    .get_mut(&activation_id)
                    .ok_or_else(|| invalid("Export consumer not found"))?;
                if activation.exports.contains(&subscription_id) {
                    return Ok((false, None, None));
                }
                if !matches!(activation.status.as_str(), "ready" | "waiting_export")
                    || !activation.attempts.is_empty()
                {
                    return Err(invalid("Consumer execution has already started"));
                }
                activation.exports.push(subscription_id.clone());
                activation.status = "waiting_export".into();
                let key = AttemptKey {
                    instance_id: self.id.clone(),
                    activation_id,
                    number: 0,
                    token: String::new(),
                };
                self.event(
                    &key,
                    "export_subscribed",
                    now_ms,
                    json!({"subscription_id":subscription_id}),
                );
            }
        }
        self.revision += 1;
        Ok((true, claimed, cleanup_claim))
    }
}

impl ActivationRecord {
    fn validate_new(&self) -> Result<(), GraphError> {
        if self.id.is_empty()
            || self.id.len() > 128
            || !self
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            || self.status != "ready"
            || !self.attempts.is_empty()
            || self.error.is_some()
            || self.child.is_some()
            || self
                .resources
                .iter()
                .any(|(key, cap)| key.is_empty() || *cap == 0)
            || self.task["id"].as_str() != Some(&self.id)
            || self.task["node"].as_str() != Some(&self.node)
        {
            return Err(invalid("Invalid initial activation record"));
        }
        self.policy.validate()
    }
}
