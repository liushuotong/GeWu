CREATE TABLE gg_export_subscriptions (
    id TEXT PRIMARY KEY,
    source_instance_id TEXT NOT NULL REFERENCES gg_instances(id),
    consumer_instance_id TEXT NOT NULL,
    consumer_activation_id TEXT NOT NULL,
    slot TEXT NOT NULL,
    status TEXT NOT NULL,
    record_json TEXT NOT NULL,
    UNIQUE(consumer_instance_id, consumer_activation_id, slot),
    FOREIGN KEY(consumer_instance_id, consumer_activation_id) REFERENCES gg_activations(instance_id, id)
);
CREATE INDEX gg_export_pending ON gg_export_subscriptions(source_instance_id, status);
CREATE INDEX gg_export_consumer ON gg_export_subscriptions(consumer_instance_id, consumer_activation_id);
CREATE INDEX gg_activation_node ON gg_activations(instance_id, json_extract(record_json, '$.node'));
