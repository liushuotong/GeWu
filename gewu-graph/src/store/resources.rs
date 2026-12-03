use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ResourceLease {
    pub ticket: u64,
    pub instance_id: String,
    pub activation_id: String,
    pub requirements: BTreeMap<String, usize>,
    pub holder: Option<AttemptKey>,
}

#[derive(Clone, Default)]
pub(super) struct ResourceLedger {
    pub limits: BTreeMap<String, usize>,
    pub leases: BTreeMap<(String, String), ResourceLease>,
}

impl ResourceLedger {
    pub fn admit(
        &mut self,
        instance: &InstanceRecord,
        activation_id: &str,
        now_ms: i64,
    ) -> Result<bool, GraphError> {
        let activation = instance
            .activations
            .get(activation_id)
            .ok_or_else(|| invalid("Activation not found"))?;
        if instance.status != "running"
            || !instance.frontier.iter().any(|id| id == activation_id)
            || !matches!(activation.status.as_str(), "ready" | "retry_wait")
            || activation.available_at_ms > now_ms
        {
            return Ok(true);
        }
        if activation.resources.is_empty() {
            return Ok(true);
        }
        for (key, cap) in &activation.resources {
            if *cap == 0 {
                return Err(invalid("Resource capacity must be positive"));
            }
            if self.limits.get(key).is_some_and(|old| old != cap) {
                return Err(invalid(format!(
                    "Conflicting frozen resource capacity: {key}"
                )));
            }
            self.limits.insert(key.clone(), *cap);
        }
        let ticket = self
            .leases
            .values()
            .map(|lease| lease.ticket)
            .max()
            .unwrap_or(0)
            + 1;
        let identity = (instance.id.clone(), activation_id.into());
        let request = self
            .leases
            .entry(identity)
            .or_insert_with(|| ResourceLease {
                ticket,
                instance_id: instance.id.clone(),
                activation_id: activation_id.into(),
                requirements: activation.resources.clone(),
                holder: None,
            });
        let ticket = request.ticket;
        let first = self
            .leases
            .values()
            .filter(|lease| lease.holder.is_none())
            .map(|lease| lease.ticket)
            .min();
        if first != Some(ticket) {
            return Ok(false);
        }
        Ok(activation.resources.iter().all(|(key, cap)| {
            self.leases
                .values()
                .filter(|lease| lease.holder.is_some() && lease.requirements.contains_key(key))
                .count()
                < *cap
        }))
    }

    pub fn after(&mut self, instance: &InstanceRecord, claimed: Option<&AttemptKey>) {
        if let Some(key) = claimed
            && let Some(lease) = self
                .leases
                .get_mut(&(instance.id.clone(), key.activation_id.clone()))
        {
            lease.holder = Some(key.clone());
        }
        self.leases.retain(|(id, activation), lease| {
            if id != &instance.id {
                return true;
            }
            let Some(activation) = instance.activations.get(activation) else {
                return true;
            };
            match activation.status.as_str() {
                "ready" | "running" | "cleanup_required" => true,
                "waiting_child" => !activation.policy.reservations.is_empty(),
                "retry_wait" => lease.holder.is_none(),
                _ => false,
            }
        });
    }
}
