use super::*;
use std::sync::Mutex;

pub struct MemoryStore {
    instances: Mutex<BTreeMap<String, InstanceRecord>>,
    changes: watch::Sender<u64>,
    retain_history: bool,
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self {
            instances: Mutex::new(BTreeMap::new()),
            changes: watch::channel(0).0,
            retain_history: true,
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

    async fn apply(&self, id: &str, command: StoreCommand) -> Result<StoreReply, GraphError> {
        let mut instances = self.instances.lock().unwrap();
        let current = instances
            .get_mut(id)
            .ok_or_else(|| invalid("Graph instance not found"))?;
        // shortcut: clone for atomic rollback; use indexed storage before long-run hosting.
        let mut next = current.clone();
        let compact = !self.retain_history && matches!(&command, StoreCommand::Advance { .. });
        let (changed, claimed) = next.transition(command)?;
        if changed {
            if compact {
                next.activations.retain(|id, activation| {
                    next.frontier.contains(id) || activation.status == "cleanup_required"
                });
                next.events.clear();
            }
            *current = next;
            self.changes.send_modify(|seq| *seq += 1);
        }
        Ok(StoreReply {
            changed,
            claimed,
            instance: current.clone(),
        })
    }
}
