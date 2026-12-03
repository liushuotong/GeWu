CREATE TABLE gg_invocations (
    parent_instance_id TEXT NOT NULL,
    parent_activation_id TEXT NOT NULL,
    slot TEXT NOT NULL,
    child_instance_id TEXT NOT NULL UNIQUE REFERENCES gg_instances(id),
    record_json TEXT NOT NULL,
    PRIMARY KEY(parent_instance_id, parent_activation_id, slot),
    FOREIGN KEY(parent_instance_id, parent_activation_id) REFERENCES gg_activations(instance_id, id)
);
