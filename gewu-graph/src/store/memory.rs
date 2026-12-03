use super::resources::ResourceLedger;
use super::*;
use std::sync::Mutex;

pub struct MemoryStore {
    instances: Mutex<BTreeMap<String, InstanceRecord>>,
    changes: watch::Sender<u64>,
    retain_history: bool,
    resources: Mutex<ResourceLedger>,
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self {
            instances: Mutex::new(BTreeMap::new()),
            changes: watch::channel(0).0,
            retain_history: true,
            resources: Mutex::new(ResourceLedger::default()),
        }
    }
}

impl MemoryStore {
    /// State-only invocations do not need a historical input/event ledger.
    pub fn transient() -> Self {
        Self {
            retain_history: false,
            ..Default::default()
        }
    }
}

#[async_trait]
impl GraphStore for MemoryStore {
    fn is_durable(&self) -> bool {
        false
    }
    fn retains_history(&self) -> bool {
        self.retain_history
    }
    fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    async fn create(&self, instance: InstanceRecord) -> Result<(), GraphError> {
        instance.validate_new()?;
        let mut instances = self.instances.lock().unwrap();
        if instances.contains_key(&instance.id) {
            return Err(invalid("Graph instance already exists"));
        }
        instances.insert(instance.id.clone(), instance);
        self.changes.send_modify(|seq| *seq += 1);
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<InstanceRecord, GraphError> {
        self.instances
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| invalid("Graph instance not found"))
    }

    async fn ensure_child(
        &self,
        parent: &AttemptKey,
        slot: &str,
        mut child: InstanceRecord,
        now_ms: i64,
    ) -> Result<ChildInvocation, GraphError> {
        child.validate_new()?;
        let invocation = ChildInvocation::for_child(parent, slot, &child)?;
        let mut instances = self.instances.lock().unwrap();
        let mut record = instances
            .get(&parent.instance_id)
            .cloned()
            .ok_or_else(|| invalid("Parent instance not found"))?;
        let (changed, _, _) = record.transition(StoreCommand::SuspendChild {
            key: parent.clone(),
            child: invocation.clone(),
            now_ms,
        })?;
        if !changed {
            return Ok(invocation);
        }
        if instances.contains_key(&child.id) {
            return Err(invalid(
                "Child instance already exists without this invocation",
            ));
        }
        invocation.inherit(&record, &mut child);
        let mut resources = self.resources.lock().unwrap();
        resources.after(&record, None);
        instances.insert(child.id.clone(), child);
        instances.insert(record.id.clone(), record);
        self.changes.send_modify(|seq| *seq += 1);
        Ok(invocation)
    }

    async fn cancel_scope(&self, id: &str, now_ms: i64) -> Result<(), GraphError> {
        let mut instances = self.instances.lock().unwrap();
        if !instances.contains_key(id) {
            return Err(invalid("Graph instance not found"));
        }
        let mut scope = std::collections::BTreeSet::from([id.to_string()]);
        loop {
            let before = scope.len();
            for instance in instances.values() {
                if instance
                    .parent
                    .as_ref()
                    .is_some_and(|p| scope.contains(&p.parent_instance_id))
                {
                    scope.insert(instance.id.clone());
                }
            }
            if before == scope.len() {
                break;
            }
        }
        for id in scope {
            instances
                .get_mut(&id)
                .unwrap()
                .transition(StoreCommand::RequestCancel { now_ms })?;
        }
        self.changes.send_modify(|seq| *seq += 1);
        Ok(())
    }

    async fn apply(&self, id: &str, command: StoreCommand) -> Result<StoreReply, GraphError> {
        if matches!(&command, StoreCommand::SuspendChild { .. }) {
            return Err(invalid("Use the atomic child store API"));
        }
        let mut instances = self.instances.lock().unwrap();
        let current = instances
            .get_mut(id)
            .ok_or_else(|| invalid("Graph instance not found"))?;
        // shortcut: clone for atomic rollback; use indexed storage before long-run hosting.
        let mut next = current.clone();
        let mut resources = self.resources.lock().unwrap();
        let mut ledger = resources.clone();
        if let StoreCommand::Claim {
            activation_id,
            now_ms,
            ..
        } = &command
            && !ledger.admit(&next, activation_id, *now_ms)?
        {
            *resources = ledger;
            return Ok(StoreReply {
                changed: false,
                claimed: None,
                cleanup_claim: None,
                instance: current.clone(),
            });
        }
        let compact = !self.retain_history && matches!(&command, StoreCommand::Advance { .. });
        let children_to_prune: Vec<_> = if compact {
            next.activations
                .values()
                .filter_map(|a| {
                    a.child
                        .as_ref()
                        .map(|child| child.child_instance_id.clone())
                })
                .collect()
        } else {
            Vec::new()
        };
        let (changed, claimed, cleanup_claim) = next.transition(command)?;
        if changed {
            ledger.after(&next, claimed.as_ref());
            if compact {
                next.activations.retain(|id, activation| {
                    next.frontier.contains(id) || activation.status == "cleanup_required"
                });
                next.events.clear();
            }
            *current = next;
            self.changes.send_modify(|seq| *seq += 1);
        }
        *resources = ledger;
        let reply = StoreReply {
            changed,
            claimed,
            cleanup_claim,
            instance: current.clone(),
        };
        if changed {
            instances.retain(|id, instance| {
                !children_to_prune.contains(id) || instance.status == "running"
            });
        }
        Ok(reply)
    }
}
