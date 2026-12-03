//! Immutable, invocation-specific accepted/settled dependencies.

use super::*;
use crate::{graph::plan::ExportPort, validation::ValidationReceipt};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportMode {
    Accepted,
    Settled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub consumer_instance_id: String,
    pub consumer_activation_id: String,
    pub slot: String,
    pub source_instance_id: String,
    pub port: String,
    pub source_activation_id: Option<String>,
    pub mode: ExportMode,
}

impl ExportRequest {
    pub fn id(&self) -> Result<String, GraphError> {
        if self.slot.is_empty() || self.slot.len() > 128 {
            return Err(invalid("Invalid export dependency slot"));
        }
        Ok(format!(
            "export-{}",
            digest_json(&json!([
                self.consumer_instance_id,
                self.consumer_activation_id,
                self.slot
            ]))?
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportSubscription {
    pub id: String,
    pub request: ExportRequest,
    pub source_binding: Option<String>,
    pub activation_id: Option<String>,
    pub status: String,
    pub value: Option<Value>,
    pub value_sha256: Option<String>,
    pub error: Option<NodeError>,
    pub candidate: Option<Value>,
    pub receipts: Vec<ValidationReceipt>,
    pub artifact_root: Option<PathBuf>,
}

impl ExportSubscription {
    pub(crate) fn new(
        request: ExportRequest,
        consumer: &InstanceRecord,
        source: &InstanceRecord,
    ) -> Result<Self, GraphError> {
        let id = request.id()?;
        let activation = consumer
            .activations
            .get(&request.consumer_activation_id)
            .ok_or_else(|| invalid("Export consumer activation not found"))?;
        if consumer.status != "running"
            || !matches!(activation.status.as_str(), "ready" | "waiting_export")
            || !activation.attempts.is_empty()
        {
            return Err(invalid(
                "Export dependencies must be frozen before consumer execution",
            ));
        }
        port(source, &request.port)?;
        Ok(Self {
            id,
            source_binding: source.binding.clone(),
            activation_id: request.source_activation_id.clone(),
            request,
            status: "pending".into(),
            value: None,
            value_sha256: None,
            error: None,
            candidate: None,
            receipts: Vec::new(),
            artifact_root: None,
        })
    }

    pub(crate) fn resolve(&mut self, source: &InstanceRecord) {
        if self.status != "pending" {
            return;
        }
        if self.source_binding != source.binding {
            self.finish(
                None,
                Some(NodeError::new(
                    "EXPORT_BINDING_MISMATCH",
                    "Source binding changed",
                    false,
                )),
                "blocked",
            );
            return;
        }
        let port = match port(source, &self.request.port) {
            Ok(port) => port,
            Err(error) => {
                self.finish(
                    None,
                    Some(NodeError::new("INVALID_EXPORT", error.to_string(), false)),
                    "blocked",
                );
                return;
            }
        };
        let matching: Vec<_> = source
            .activations
            .values()
            .filter(|a| a.node == port.node)
            .collect();
        if self.activation_id.is_none() {
            if matching.len() > 1 {
                self.finish(
                    None,
                    Some(NodeError::new(
                        "AMBIGUOUS_EXPORT",
                        "Repeated source nodes require an explicit activation identity",
                        false,
                    )),
                    "blocked",
                );
                return;
            }
            self.activation_id = matching.first().map(|a| a.id.clone());
        }
        let activation = self
            .activation_id
            .as_ref()
            .and_then(|id| source.activations.get(id));
        if let Some(activation) = activation {
            if activation.node != port.node {
                self.finish(
                    None,
                    Some(NodeError::new(
                        "INVALID_EXPORT_ACTIVATION",
                        "Activation does not implement this port",
                        false,
                    )),
                    "blocked",
                );
                return;
            }
            if activation.status == "accepted" {
                if let Some(attempt) = activation.attempts.last()
                    && let Some(output) = &attempt.output
                    && let Some(candidate) = output.get("Subgraph").or_else(|| {
                        output
                            .get("Node")
                            .and_then(|node| node.get("Partial").or_else(|| node.get("Send")))
                    })
                    && let Some(value) = candidate.pointer(&port.pointer)
                {
                    self.candidate = Some(candidate.clone());
                    self.receipts = attempt.receipts.clone();
                    self.artifact_root = source.options.workspace_root.as_ref().map(|root| {
                        root.join(&source.id)
                            .join(&activation.id)
                            .join(format!("{}-{}", attempt.key.number, attempt.key.token))
                            .join("artifacts")
                    });
                    self.finish(Some(value.clone()), None, "accepted");
                    return;
                }
                self.finish(
                    None,
                    Some(NodeError::new(
                        "INVALID_EXPORT_OUTPUT",
                        "Accepted source output does not satisfy the port",
                        false,
                    )),
                    "blocked",
                );
                return;
            }
            if activation.status == "failed" {
                let error = activation.error.clone().unwrap_or_else(|| {
                    NodeError::new("EXPORT_FAILED", "Source activation failed", false)
                });
                let status = if error.code == "CANCELLED" {
                    "cancelled"
                } else {
                    "failed"
                };
                self.finish(None, Some(error), status);
                return;
            }
        }
        if source.status != "running" {
            self.finish(
                None,
                Some(NodeError::new(
                    "EXPORT_BLOCKED",
                    source.error.clone().unwrap_or_else(|| {
                        "Source terminated without accepting this export".into()
                    }),
                    false,
                )),
                "blocked",
            );
        }
    }

    fn finish(&mut self, output: Option<Value>, error: Option<NodeError>, outcome: &str) {
        self.error = error.clone();
        match self.request.mode {
            ExportMode::Accepted => {
                self.status = if output.is_some() { "ready" } else { "blocked" }.into();
                self.value = output;
            }
            ExportMode::Settled => {
                self.status = "ready".into();
                self.value = Some(
                    json!({"status":outcome,"output":output,"error":error,"source_instance_id":self.request.source_instance_id,"activation_id":self.activation_id}),
                );
            }
        }
        self.value_sha256 = self
            .value
            .as_ref()
            .and_then(|value| digest_json(value).ok());
    }

    pub fn verify(&self) -> Result<(), GraphError> {
        if self.status != "ready" {
            return Err(invalid("Export dependency is not ready"));
        }
        if self.value.as_ref().map(digest_json).transpose()? != self.value_sha256
            || self.value_sha256.is_none()
        {
            return Err(invalid("Export dependency value digest mismatch"));
        }
        if let Some(candidate) = &self.candidate {
            for receipt in &self.receipts {
                receipt.verify(
                    candidate,
                    self.artifact_root
                        .as_deref()
                        .unwrap_or_else(|| std::path::Path::new("")),
                )?;
            }
        }
        Ok(())
    }
}

pub(super) fn port(source: &InstanceRecord, name: &str) -> Result<ExportPort, GraphError> {
    let value = source
        .manifest
        .as_ref()
        .and_then(|m| m.get("plan"))
        .and_then(|p| p.get("exports"))
        .and_then(|ports| ports.get(name))
        .ok_or_else(|| invalid("Unknown exported port"))?;
    serde_json::from_value(value.clone()).map_err(|e| invalid(e.to_string()))
}

pub(super) fn update_consumer(
    instance: &mut InstanceRecord,
    subscriptions: &BTreeMap<String, ExportSubscription>,
    now_ms: i64,
) {
    let mut updated = Vec::new();
    for activation in instance.activations.values_mut() {
        if activation.status != "waiting_export" {
            continue;
        }
        let dependencies: Vec<_> = activation
            .exports
            .iter()
            .filter_map(|id| subscriptions.get(id))
            .collect();
        if dependencies.len() != activation.exports.len() {
            continue;
        }
        if let Some(blocked) = dependencies.iter().find(|sub| sub.status == "blocked") {
            activation.status = "failed".into();
            activation.error = Some(NodeError::new(
                "DEPENDENCY_FAILED",
                format!("Export dependency blocked: {}", blocked.id),
                false,
            ));
            updated.push((
                activation.id.clone(),
                activation.node.clone(),
                "export_blocked",
            ));
        } else if dependencies.iter().all(|sub| sub.status == "ready") {
            activation.status = "ready".into();
            updated.push((
                activation.id.clone(),
                activation.node.clone(),
                "export_ready",
            ));
        }
    }
    for (activation, node, kind) in updated {
        instance.event_seq += 1;
        instance.revision += 1;
        instance.events.push(RuntimeEvent {
            seq: instance.event_seq,
            id: uuid::Uuid::new_v4().to_string(),
            kind: kind.into(),
            activation_id: activation,
            node,
            attempt: 0,
            at_ms: now_ms,
            data: Value::Null,
        });
    }
}
