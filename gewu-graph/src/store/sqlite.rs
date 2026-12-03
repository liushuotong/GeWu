//! Normalized SQLite records; no callbacks or pool reacquisition inside transactions.

use super::resources::ResourceLedger;
use super::*;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
mod export_storage;

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_graph_runtime.sql"),
    include_str!("migrations/0002_child_invocations.sql"),
    include_str!("migrations/0003_export_subscriptions.sql"),
];

pub struct SqliteStore {
    pool: SqlitePool,
    changes: watch::Sender<u64>,
}

impl SqliteStore {
    pub async fn new(pool: SqlitePool) -> Result<Self, GraphError> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db_error)?;
        sqlx::query("CREATE TABLE IF NOT EXISTS gg_schema_migrations (version INTEGER PRIMARY KEY, checksum TEXT NOT NULL)")
            .execute(&mut *tx).await.map_err(db_error)?;
        let versions: Vec<(i64, String)> =
            sqlx::query_as("SELECT version, checksum FROM gg_schema_migrations ORDER BY version")
                .fetch_all(&mut *tx)
                .await
                .map_err(db_error)?;
        for (index, (version, hash)) in versions.iter().enumerate() {
            if *version != index as i64 + 1
                || MIGRATIONS
                    .get(index)
                    .is_none_or(|sql| format!("{:x}", Sha256::digest(sql.as_bytes())) != *hash)
            {
                return Err(invalid("Graph migration version/checksum mismatch"));
            }
        }
        for (index, migration) in MIGRATIONS.iter().enumerate().skip(versions.len()) {
            sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(migration))
                .await
                .map_err(db_error)?;
            sqlx::query("INSERT INTO gg_schema_migrations(version,checksum) VALUES (?,?)")
                .bind(index as i64 + 1)
                .bind(format!("{:x}", Sha256::digest(migration.as_bytes())))
                .execute(&mut *tx)
                .await
                .map_err(db_error)?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(Self {
            pool,
            changes: watch::channel(0).0,
        })
    }

    /// Caller owns the transaction/commit and any domain rows on this connection.
    pub async fn create_in(
        &self,
        connection: &mut SqliteConnection,
        instance: &InstanceRecord,
    ) -> Result<(), GraphError> {
        instance.validate_new()?;
        if instance.binding.is_none() || instance.manifest.is_none() {
            return Err(invalid("Durable graphs require registered plan bindings"));
        }
        sqlx::query("INSERT INTO gg_instances(id,revision,status,metadata_json,checkpoint_json) VALUES (?,?,?,?,?)")
            .bind(&instance.id).bind(instance.revision as i64).bind(&instance.status)
            .bind(metadata(instance)?).bind(text(&instance.checkpoint)?)
            .execute(&mut *connection).await.map_err(db_error)?;
        persist_records(connection, instance).await
    }

    async fn read(&self, id: &str, history: bool) -> Result<InstanceRecord, GraphError> {
        let mut tx = self.pool.begin().await.map_err(db_error)?;
        let mut instance = load_header(&mut tx, id, true).await?;
        if history {
            let rows = sqlx::query(
                "SELECT record_json FROM gg_activations WHERE instance_id=? ORDER BY id",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(db_error)?;
            for row in rows {
                load_activation(&mut tx, &mut instance, parse(row.get("record_json"))?, true)
                    .await?;
            }
        } else {
            load_frontier(&mut tx, &mut instance).await?;
        }
        if history {
            let rows =
                sqlx::query("SELECT record_json FROM gg_events WHERE instance_id=? ORDER BY seq")
                    .bind(id)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(db_error)?;
            for row in rows {
                instance.events.push(parse(row.get("record_json"))?);
            }
        }
        tx.commit().await.map_err(db_error)?;
        Ok(instance)
    }
}

#[async_trait]
impl GraphStore for SqliteStore {
    fn is_durable(&self) -> bool {
        true
    }
    fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    async fn create(&self, instance: InstanceRecord) -> Result<(), GraphError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        self.create_in(&mut tx, &instance).await?;
        tx.commit().await.map_err(db_error)?;
        self.changes.send_modify(|seq| *seq += 1);
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<InstanceRecord, GraphError> {
        self.read(id, true).await
    }
    async fn snapshot(&self, id: &str) -> Result<InstanceRecord, GraphError> {
        self.read(id, false).await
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
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let mut record = load_header(&mut tx, &parent.instance_id, false).await?;
        let json: String = sqlx::query_scalar(
            "SELECT record_json FROM gg_activations WHERE instance_id=? AND id=?",
        )
        .bind(&parent.instance_id)
        .bind(&parent.activation_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        load_activation(&mut tx, &mut record, parse(&json)?, false).await?;
        let revision = record.revision;
        let event_seq = record.event_seq;
        let (changed, _, _) = record.transition(StoreCommand::SuspendChild {
            key: parent.clone(),
            child: invocation.clone(),
            now_ms,
        })?;
        if changed {
            invocation.inherit(&record, &mut child);
            self.create_in(&mut tx, &child).await?;
            sqlx::query("INSERT INTO gg_invocations(parent_instance_id,parent_activation_id,slot,child_instance_id,record_json) VALUES (?,?,?,?,?)")
                .bind(&parent.instance_id).bind(&parent.activation_id).bind(slot).bind(&child.id).bind(text(&invocation)?)
                .execute(&mut *tx).await.map_err(db_error)?;
            record.events.retain(|event| event.seq > event_seq);
            save_record(&mut tx, &record, revision, false).await?;
            let mut resources = load_resources(&mut tx).await?;
            resources.after(&record, None);
            persist_resources(&mut tx, &resources).await?;
        }
        tx.commit().await.map_err(db_error)?;
        if changed {
            self.changes.send_modify(|seq| *seq += 1);
        }
        Ok(invocation)
    }

    async fn cancel_scope(&self, id: &str, now_ms: i64) -> Result<(), GraphError> {
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        load_header(&mut tx, id, false).await?;
        let ids:Vec<String>=sqlx::query_scalar("WITH RECURSIVE scope(id) AS (SELECT ? UNION ALL SELECT child_instance_id FROM gg_invocations JOIN scope ON parent_instance_id=scope.id) SELECT id FROM scope")
            .bind(id).fetch_all(&mut *tx).await.map_err(db_error)?;
        for id in ids {
            let mut instance = load_header(&mut tx, &id, false).await?;
            let revision = instance.revision;
            let (changed, _, _) = instance.transition(StoreCommand::RequestCancel { now_ms })?;
            if changed {
                save_record(&mut tx, &instance, revision, false).await?;
            }
        }
        tx.commit().await.map_err(db_error)?;
        self.changes.send_modify(|seq| *seq += 1);
        Ok(())
    }

    async fn subscribe_export(
        &self,
        request: exports::ExportRequest,
    ) -> Result<exports::ExportSubscription, GraphError> {
        export_storage::subscribe(self, request).await
    }

    async fn exports_for(
        &self,
        instance: &str,
        activation: &str,
    ) -> Result<Vec<exports::ExportSubscription>, GraphError> {
        export_storage::for_consumer(&self.pool, instance, activation).await
    }

    async fn apply(&self, id: &str, command: StoreCommand) -> Result<StoreReply, GraphError> {
        if matches!(
            &command,
            StoreCommand::SuspendChild { .. } | StoreCommand::BindExport { .. }
        ) {
            return Err(invalid("Use the atomic child/export store API"));
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(db_error)?;
        let mut instance = load_header(&mut tx, id, false).await?;
        let target = match &command {
            StoreCommand::Claim { activation_id, .. }
            | StoreCommand::StopWaiting { activation_id, .. }
            | StoreCommand::ReattachChild { activation_id, .. }
            | StoreCommand::BindExport { activation_id, .. } => Some(activation_id.as_str()),
            StoreCommand::Renew { key, .. }
            | StoreCommand::Settle { key, .. }
            | StoreCommand::Observe { key, .. }
            | StoreCommand::ClaimCleanup { key, .. }
            | StoreCommand::SuspendChild { key, .. } => Some(key.activation_id.as_str()),
            StoreCommand::RenewCleanup { key, .. } | StoreCommand::FinishCleanup { key, .. } => {
                Some(key.attempt.activation_id.as_str())
            }
            _ => None,
        };
        if let Some(target) = target {
            let json: String = sqlx::query_scalar(
                "SELECT record_json FROM gg_activations WHERE instance_id=? AND id=?",
            )
            .bind(id)
            .bind(target)
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
            load_activation(&mut tx, &mut instance, parse(&json)?, false).await?;
        } else {
            load_frontier(&mut tx, &mut instance).await?;
        }
        if let StoreCommand::Observe {
            key, id: source_id, ..
        } = &command
        {
            let event_id = format!("{}:{}:{}", key.activation_id, key.number, source_id);
            let json: Option<String> = sqlx::query_scalar(
                "SELECT record_json FROM gg_events WHERE instance_id=? AND id=?",
            )
            .bind(id)
            .bind(event_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
            if let Some(json) = json {
                instance.events.push(parse(&json)?);
            }
        }
        let revision = instance.revision;
        let old_event_seq = instance.event_seq;
        let advancing = matches!(&command, StoreCommand::Advance { .. });
        let resources_changed = matches!(
            &command,
            StoreCommand::Claim { .. }
                | StoreCommand::Settle { .. }
                | StoreCommand::FinishCleanup { .. }
                | StoreCommand::StopWaiting { .. }
        );
        let mut resources = if resources_changed {
            Some(load_resources(&mut tx).await?)
        } else {
            None
        };
        if let StoreCommand::Claim {
            activation_id,
            now_ms,
            ..
        } = &command
            && !resources
                .as_mut()
                .unwrap()
                .admit(&instance, activation_id, *now_ms)?
        {
            persist_resources(&mut tx, resources.as_ref().unwrap()).await?;
            tx.commit().await.map_err(db_error)?;
            return Ok(StoreReply {
                changed: false,
                claimed: None,
                cleanup_claim: None,
                instance,
            });
        }
        let (changed, claimed, cleanup_claim) = instance.transition(command)?;
        if changed {
            instance.events.retain(|event| event.seq > old_event_seq);
            save_record(&mut tx, &instance, revision, advancing).await?;
            export_storage::refresh(&mut tx, id).await?;
            if let Some(resources) = &mut resources {
                resources.after(&instance, claimed.as_ref());
                persist_resources(&mut tx, resources).await?;
            }
        }
        tx.commit().await.map_err(db_error)?;
        if changed {
            self.changes.send_modify(|seq| *seq += 1);
        }
        // Mutation replies contain only the command's working set, not the history.
        Ok(StoreReply {
            changed,
            claimed,
            cleanup_claim,
            instance,
        })
    }
}

async fn load_header(
    connection: &mut SqliteConnection,
    id: &str,
    checkpoint: bool,
) -> Result<InstanceRecord, GraphError> {
    let sql = if checkpoint {
        "SELECT metadata_json,checkpoint_json FROM gg_instances WHERE id=?"
    } else {
        "SELECT metadata_json FROM gg_instances WHERE id=?"
    };
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(db_error)?
        .ok_or_else(|| invalid("Graph instance not found"))?;
    let mut instance: InstanceRecord = parse(row.get("metadata_json"))?;
    if checkpoint {
        instance.checkpoint = parse(row.get("checkpoint_json"))?;
    }
    Ok(instance)
}

async fn load_activation(
    connection: &mut SqliteConnection,
    instance: &mut InstanceRecord,
    mut activation: ActivationRecord,
    history: bool,
) -> Result<(), GraphError> {
    let sql = if history {
        "SELECT record_json FROM gg_attempts WHERE instance_id=? AND activation_id=? ORDER BY number"
    } else {
        "SELECT record_json FROM gg_attempts WHERE instance_id=? AND activation_id=? ORDER BY number DESC LIMIT 1"
    };
    let rows = sqlx::query(sql)
        .bind(&instance.id)
        .bind(&activation.id)
        .fetch_all(&mut *connection)
        .await
        .map_err(db_error)?;
    for row in rows {
        activation.attempts.push(parse(row.get("record_json"))?);
    }
    instance
        .activations
        .insert(activation.id.clone(), activation);
    Ok(())
}

async fn load_frontier(
    connection: &mut SqliteConnection,
    instance: &mut InstanceRecord,
) -> Result<(), GraphError> {
    for id in instance.frontier.clone() {
        let json: String = sqlx::query_scalar(
            "SELECT record_json FROM gg_activations WHERE instance_id=? AND id=?",
        )
        .bind(&instance.id)
        .bind(id)
        .fetch_one(&mut *connection)
        .await
        .map_err(db_error)?;
        load_activation(connection, instance, parse(&json)?, false).await?;
    }
    Ok(())
}

async fn load_resources(connection: &mut SqliteConnection) -> Result<ResourceLedger, GraphError> {
    let mut ledger = ResourceLedger::default();
    let limits: Vec<(String, i64)> = sqlx::query_as("SELECT key,capacity FROM gg_resource_limits")
        .fetch_all(&mut *connection)
        .await
        .map_err(db_error)?;
    ledger.limits = limits
        .into_iter()
        .map(|(key, cap)| (key, cap as usize))
        .collect();
    let rows = sqlx::query(
        "SELECT instance_id,activation_id,record_json FROM gg_resource_leases ORDER BY ticket",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(db_error)?;
    for row in rows {
        ledger.leases.insert(
            (row.get("instance_id"), row.get("activation_id")),
            parse(row.get("record_json"))?,
        );
    }
    Ok(ledger)
}

async fn persist_resources(
    connection: &mut SqliteConnection,
    ledger: &ResourceLedger,
) -> Result<(), GraphError> {
    for (key, cap) in &ledger.limits {
        sqlx::query("INSERT INTO gg_resource_limits(key,capacity) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET capacity=excluded.capacity")
            .bind(key).bind(*cap as i64).execute(&mut *connection).await.map_err(db_error)?;
    }
    let existing: Vec<(String, String)> =
        sqlx::query_as("SELECT instance_id,activation_id FROM gg_resource_leases")
            .fetch_all(&mut *connection)
            .await
            .map_err(db_error)?;
    for (instance, activation) in existing {
        if !ledger
            .leases
            .contains_key(&(instance.clone(), activation.clone()))
        {
            sqlx::query("DELETE FROM gg_resource_leases WHERE instance_id=? AND activation_id=?")
                .bind(instance)
                .bind(activation)
                .execute(&mut *connection)
                .await
                .map_err(db_error)?;
        }
    }
    for lease in ledger.leases.values() {
        sqlx::query("INSERT INTO gg_resource_leases(instance_id,activation_id,ticket,record_json) VALUES (?,?,?,?) ON CONFLICT(instance_id,activation_id) DO UPDATE SET record_json=excluded.record_json")
            .bind(&lease.instance_id).bind(&lease.activation_id).bind(lease.ticket as i64).bind(text(lease)?)
            .execute(&mut *connection).await.map_err(db_error)?;
    }
    Ok(())
}

async fn persist_records(
    connection: &mut SqliteConnection,
    instance: &InstanceRecord,
) -> Result<(), GraphError> {
    for activation in instance.activations.values() {
        let mut record = activation.clone();
        record.attempts.clear();
        sqlx::query("INSERT INTO gg_activations(instance_id,id,status,available_at_ms,record_json) VALUES (?,?,?,?,?) ON CONFLICT(instance_id,id) DO UPDATE SET status=excluded.status,available_at_ms=excluded.available_at_ms,record_json=excluded.record_json")
            .bind(&instance.id).bind(&record.id).bind(&record.status).bind(record.available_at_ms).bind(text(&record)?)
            .execute(&mut *connection).await.map_err(db_error)?;
        for attempt in &activation.attempts {
            sqlx::query("INSERT INTO gg_attempts(instance_id,activation_id,number,token,status,lease_until_ms,record_json) VALUES (?,?,?,?,?,?,?) ON CONFLICT(instance_id,activation_id,number) DO UPDATE SET token=excluded.token,status=excluded.status,lease_until_ms=excluded.lease_until_ms,record_json=excluded.record_json")
                .bind(&instance.id).bind(&activation.id).bind(attempt.key.number).bind(&attempt.key.token)
                .bind(&attempt.status).bind(attempt.lease_until_ms).bind(text(attempt)?)
                .execute(&mut *connection).await.map_err(db_error)?;
        }
    }
    for event in &instance.events {
        sqlx::query("INSERT INTO gg_events(instance_id,seq,id,record_json) VALUES (?,?,?,?)")
            .bind(&instance.id)
            .bind(event.seq as i64)
            .bind(&event.id)
            .bind(text(event)?)
            .execute(&mut *connection)
            .await
            .map_err(db_error)?;
    }
    Ok(())
}

async fn save_record(
    connection: &mut SqliteConnection,
    instance: &InstanceRecord,
    revision: u64,
    checkpoint: bool,
) -> Result<(), GraphError> {
    let updated = sqlx::query(
        "UPDATE gg_instances SET revision=?,status=?,metadata_json=? WHERE id=? AND revision=?",
    )
    .bind(instance.revision as i64)
    .bind(&instance.status)
    .bind(metadata(instance)?)
    .bind(&instance.id)
    .bind(revision as i64)
    .execute(&mut *connection)
    .await
    .map_err(db_error)?;
    if updated.rows_affected() != 1 {
        return Err(invalid("Graph instance revision conflict"));
    }
    if checkpoint {
        sqlx::query("UPDATE gg_instances SET checkpoint_json=? WHERE id=?")
            .bind(text(&instance.checkpoint)?)
            .bind(&instance.id)
            .execute(&mut *connection)
            .await
            .map_err(db_error)?;
    }
    persist_records(connection, instance).await
}

fn metadata(instance: &InstanceRecord) -> Result<String, GraphError> {
    let mut record = instance.clone();
    record.activations.clear();
    record.events.clear();
    record.checkpoint = Value::Null;
    text(&record)
}
fn text(value: &impl Serialize) -> Result<String, GraphError> {
    serde_json::to_string(value).map_err(|e| invalid(e.to_string()))
}
fn parse<T: DeserializeOwned>(json: &str) -> Result<T, GraphError> {
    serde_json::from_str(json).map_err(|e| invalid(format!("Corrupt graph record: {e}")))
}
fn db_error(error: sqlx::Error) -> GraphError {
    invalid(format!("Graph SQLite: {error}"))
}
