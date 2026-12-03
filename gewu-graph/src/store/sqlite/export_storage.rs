use super::*;
use crate::store::exports::{ExportRequest, ExportSubscription};

pub(super) async fn subscribe(
    store: &SqliteStore,
    request: ExportRequest,
) -> Result<ExportSubscription, GraphError> {
    let id = request.id()?;
    let mut tx = store
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(db_error)?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT record_json FROM gg_export_subscriptions WHERE id=?")
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?;
    if let Some(existing) = existing {
        let subscription: ExportSubscription = parse(&existing)?;
        if subscription.request != request {
            return Err(invalid("Conflicting export subscription"));
        }
        tx.commit().await.map_err(db_error)?;
        return Ok(subscription);
    }
    let source = load_source(&mut tx, &request.source_instance_id, &request.port).await?;
    let mut consumer = load_header(&mut tx, &request.consumer_instance_id, false).await?;
    load_frontier(&mut tx, &mut consumer).await?;
    let mut subscription = ExportSubscription::new(request.clone(), &consumer, &source)?;
    subscription.resolve(&source);
    let revision = consumer.revision;
    let now = now_ms();
    consumer.transition(StoreCommand::BindExport {
        activation_id: request.consumer_activation_id,
        subscription_id: id,
        now_ms: now,
    })?;
    save_subscription(&mut tx, &subscription).await?;
    let subscriptions = consumer_subscriptions(&mut tx, &consumer.id).await?;
    exports::update_consumer(&mut consumer, &subscriptions, now);
    save_record(&mut tx, &consumer, revision, false).await?;
    tx.commit().await.map_err(db_error)?;
    store.changes.send_modify(|seq| *seq += 1);
    Ok(subscription)
}

pub(super) async fn for_consumer(
    pool: &SqlitePool,
    instance: &str,
    activation: &str,
) -> Result<Vec<ExportSubscription>, GraphError> {
    let rows=sqlx::query("SELECT record_json FROM gg_export_subscriptions WHERE consumer_instance_id=? AND consumer_activation_id=? ORDER BY slot")
        .bind(instance).bind(activation).fetch_all(pool).await.map_err(db_error)?;
    rows.iter()
        .map(|row| parse(row.get("record_json")))
        .collect()
}

pub(super) async fn refresh(
    connection: &mut SqliteConnection,
    source_id: &str,
) -> Result<(), GraphError> {
    let rows=sqlx::query("SELECT record_json FROM gg_export_subscriptions WHERE source_instance_id=? AND status='pending' ORDER BY id")
        .bind(source_id).fetch_all(&mut *connection).await.map_err(db_error)?;
    let mut consumers = std::collections::BTreeSet::new();
    for row in rows {
        let mut subscription: ExportSubscription = parse(row.get("record_json"))?;
        let source = load_source(connection, source_id, &subscription.request.port).await?;
        subscription.resolve(&source);
        consumers.insert(subscription.request.consumer_instance_id.clone());
        save_subscription(connection, &subscription).await?;
    }
    for id in consumers {
        let mut consumer = load_header(connection, &id, false).await?;
        load_frontier(connection, &mut consumer).await?;
        let revision = consumer.revision;
        let subscriptions = consumer_subscriptions(connection, &id).await?;
        exports::update_consumer(&mut consumer, &subscriptions, now_ms());
        if consumer.revision != revision {
            save_record(connection, &consumer, revision, false).await?;
        }
    }
    Ok(())
}

async fn consumer_subscriptions(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<BTreeMap<String, ExportSubscription>, GraphError> {
    let rows =
        sqlx::query("SELECT record_json FROM gg_export_subscriptions WHERE consumer_instance_id=?")
            .bind(id)
            .fetch_all(&mut *connection)
            .await
            .map_err(db_error)?;
    let mut subscriptions = BTreeMap::new();
    for row in rows {
        let sub: ExportSubscription = parse(row.get("record_json"))?;
        subscriptions.insert(sub.id.clone(), sub);
    }
    Ok(subscriptions)
}

async fn load_source(
    connection: &mut SqliteConnection,
    id: &str,
    name: &str,
) -> Result<InstanceRecord, GraphError> {
    let mut source = load_header(connection, id, false).await?;
    let port = exports::port(&source, name)?;
    let rows=sqlx::query("SELECT record_json FROM gg_activations WHERE instance_id=? AND json_extract(record_json,'$.node')=? ORDER BY id")
        .bind(id).bind(port.node).fetch_all(&mut *connection).await.map_err(db_error)?;
    for row in rows {
        load_activation(
            connection,
            &mut source,
            parse(row.get("record_json"))?,
            false,
        )
        .await?;
    }
    Ok(source)
}

async fn save_subscription(
    connection: &mut SqliteConnection,
    sub: &ExportSubscription,
) -> Result<(), GraphError> {
    sqlx::query("INSERT INTO gg_export_subscriptions(id,source_instance_id,consumer_instance_id,consumer_activation_id,slot,status,record_json) VALUES (?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET status=excluded.status,record_json=excluded.record_json")
        .bind(&sub.id).bind(&sub.request.source_instance_id).bind(&sub.request.consumer_instance_id).bind(&sub.request.consumer_activation_id).bind(&sub.request.slot).bind(&sub.status).bind(text(sub)?)
        .execute(&mut *connection).await.map_err(db_error)?;
    Ok(())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
