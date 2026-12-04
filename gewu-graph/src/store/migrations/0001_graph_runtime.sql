CREATE TABLE gg_instances (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    checkpoint_json TEXT NOT NULL
);
CREATE INDEX gg_instances_status ON gg_instances(status, id);
CREATE TABLE gg_activations (
    instance_id TEXT NOT NULL REFERENCES gg_instances(id),
    id TEXT NOT NULL,
    status TEXT NOT NULL,
    available_at_ms INTEGER NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY(instance_id, id)
);
CREATE INDEX gg_activations_status ON gg_activations(instance_id, status);
CREATE TABLE gg_attempts (
    instance_id TEXT NOT NULL,
    activation_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    token TEXT NOT NULL,
    status TEXT NOT NULL,
    lease_until_ms INTEGER NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY(instance_id, activation_id, number),
    FOREIGN KEY(instance_id, activation_id) REFERENCES gg_activations(instance_id, id)
);
CREATE INDEX gg_attempts_expiry ON gg_attempts(status, lease_until_ms);
CREATE TABLE gg_events (
    instance_id TEXT NOT NULL REFERENCES gg_instances(id),
    seq INTEGER NOT NULL,
    id TEXT NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY(instance_id, seq),
    UNIQUE(instance_id, id)
);
CREATE TABLE gg_resource_limits (
    key TEXT PRIMARY KEY,
    capacity INTEGER NOT NULL CHECK(capacity > 0)
);
CREATE TABLE gg_resource_leases (
    instance_id TEXT NOT NULL,
    activation_id TEXT NOT NULL,
    ticket INTEGER NOT NULL,
    record_json TEXT NOT NULL,
    PRIMARY KEY(instance_id, activation_id),
    FOREIGN KEY(instance_id, activation_id) REFERENCES gg_activations(instance_id, id)
);
CREATE INDEX gg_resource_ticket ON gg_resource_leases(ticket);
