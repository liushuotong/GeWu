//! Atomic execution commands shared by memory and optional durable stores.

pub mod memory;

use crate::{
    GraphError, NodeError,
    runtime::NodePolicy,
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
}

#[derive(Debug, Clone)]
pub struct StoreReply {
    pub changed: bool,
    pub claimed: Option<AttemptKey>,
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
            || self
                .frontier
                .iter()
                .any(|id| !self.activations.contains_key(id))
        {
            return Err(invalid("Invalid initial execution record"));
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
    ) -> Result<(bool, Option<AttemptKey>), GraphError> {
        let mut claimed = None;
        match command {
            StoreCommand::Claim {
                activation_id,
                now_ms,
                lease_until_ms,
            } => {
                if self.status != "running" || !self.frontier.contains(&activation_id) {
                    return Ok((false, None));
                }
                let activation = self
                    .activations
                    .get_mut(&activation_id)
                    .ok_or_else(|| invalid("Activation not found"))?;
                if !matches!(activation.status.as_str(), "ready" | "retry_wait")
                    || activation.available_at_ms > now_ms
                {
                    return Ok((false, None));
                }
                if activation.attempts.len() >= activation.policy.max_attempts as usize
                    || lease_until_ms <= now_ms
                {
                    return Err(invalid("Invalid attempt budget or lease"));
                }
                let key = AttemptKey {
                    instance_id: self.id.clone(),
                    activation_id,
                    number: activation.attempts.len() as u32 + 1,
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
                    return Ok((false, None));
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
                        || result.error.as_ref().is_none_or(|e| !e.retryable)
                        || key.number >= activation.policy.max_attempts)
                {
                    return Err(invalid("Invalid retry transition"));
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
                    return Ok((false, None));
                }
                if self.status != "running"
                    || !self.frontier.iter().all(|id| {
                        matches!(
                            self.activations[id].status.as_str(),
                            "accepted" | "failed" | "cleanup_required"
                        )
                    })
                {
                    return Err(invalid("Superstep has unsettled activations"));
                }
                if next.iter().any(|a| self.activations.contains_key(&a.id)) {
                    return Err(invalid("Duplicate successor activation"));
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
                        return Ok((false, None));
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
                        expired.push(attempt.key.clone());
                    }
                }
                if expired.is_empty() {
                    return Ok((false, None));
                }
                for key in expired {
                    self.event(&key, "cleanup_required", now_ms, Value::Null);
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
                if !matches!(activation.status.as_str(), "ready" | "retry_wait") {
                    return Ok((false, None));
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
        }
        self.revision += 1;
        Ok((true, claimed))
    }
}
