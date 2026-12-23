-- Class-scoped sync state is stored separately from legacy state.
CREATE TABLE matrix.class_sync_checkpoints (
    tenant_id TEXT NOT NULL,
    source_name TEXT NOT NULL,
    entity TEXT NOT NULL,
    version TEXT NOT NULL,
    class_name TEXT NOT NULL,
    watermark TEXT,
    tie_break TEXT,
    event_position TEXT,
    schema_fingerprint TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, source_name, entity, version, class_name)
);

CREATE TABLE matrix.class_schema_fingerprints (
    tenant_id TEXT NOT NULL,
    source_name TEXT NOT NULL,
    entity TEXT NOT NULL,
    version TEXT NOT NULL,
    class_name TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    columns_json JSONB NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, source_name, entity, version, class_name)
);

CREATE TABLE matrix.class_state_backfilled (
    tenant_id TEXT NOT NULL,
    source_name TEXT NOT NULL,
    version TEXT NOT NULL,
    PRIMARY KEY (tenant_id, source_name, version)
);

ALTER TABLE matrix.sync_runs ADD COLUMN class_name TEXT;
ALTER TABLE matrix.sync_runs ADD COLUMN source_version TEXT;
ALTER TABLE matrix.mapping_jobs ADD COLUMN class_name TEXT;
ALTER TABLE matrix.mapping_runs ADD COLUMN class_name TEXT;

CREATE INDEX idx_sync_runs_class ON matrix.sync_runs
    (tenant_id, source_name, entity, source_version, class_name, started_at DESC);
