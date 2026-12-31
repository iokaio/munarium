-- SPDX-License-Identifier: Apache-2.0
-- This is an index of local audit events, independent of destination count.
-- Full top-level transaction IDs survive tuple freezing. The sequence only
-- orders events within one writer. Never advance by sequence alone.
CREATE TABLE audit_export_events (
    writer BIGINT NOT NULL DEFAULT pg_current_xact_id()::text::bigint,
    serial BIGINT GENERATED ALWAYS AS IDENTITY,
    source TEXT NOT NULL,
    tenant_id TEXT,
    row_key TEXT,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    indexed_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    metadata JSONB,
    destination TEXT,
    PRIMARY KEY (writer, serial)
);
CREATE INDEX audit_export_age ON audit_export_events (indexed_at);
CREATE INDEX audit_export_by_origin ON audit_export_events (source, tenant_id, row_key)
    WHERE row_key IS NOT NULL;

-- The cursor describes the end of pending when present. The next read
-- is forbidden until acknowledgment clears pending and moves the chain.
CREATE TABLE audit_export_destinations (
    name TEXT PRIMARY KEY,
    rejected BIGINT NOT NULL DEFAULT 0,
    writer BIGINT NOT NULL DEFAULT 0,
    serial BIGINT NOT NULL DEFAULT 0,
    number BIGINT NOT NULL DEFAULT 0,
    previous TEXT NOT NULL DEFAULT repeat('0',64),
    pending BYTEA CHECK (octet_length(pending) <= 262144),
    pending_hash TEXT,
    oldest TIMESTAMPTZ,
    last_success TIMESTAMPTZ,
    failure TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    retry_at TIMESTAMPTZ,
    CHECK ((pending IS NULL) = (pending_hash IS NULL))
);

-- The serial here is only a registration boundary. Delivery uses the
-- (writer, serial) cursor. Keep expiry counts separate from the row
-- locked during HTTP attempts, so a slow receiver cannot block cleanup.
CREATE TABLE audit_export_registrations (
    name TEXT PRIMARY KEY,
    definition TEXT NOT NULL,
    first_serial BIGINT NOT NULL DEFAULT nextval('audit_export_events_serial_seq'),
    tenants TEXT[],
    sources TEXT[],
    configured_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    expired_count BIGINT NOT NULL DEFAULT 0
);

-- A statement-level check avoids one lookup and trigger call per inserted
-- row when export is off. No backfill. Transition tables exist only for
-- the triggering statement. Project only the fields needed for delivery.
CREATE FUNCTION audit_export_capture() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM audit_export_registrations
                   WHERE configured_at > statement_timestamp() - interval '30 days') THEN
        RETURN NULL;
    END IF;
    IF TG_TABLE_NAME = 'interactions' THEN
        INSERT INTO audit_export_events (source,tenant_id,row_key,recorded_at,metadata)
        SELECT 'interactions',tenant_id,id,created_at,jsonb_build_object(
            'plane', CASE WHEN plane IN ('rest','grpc','mcp') THEN plane END,
            'route', CASE WHEN octet_length(route_template) <= 512 THEN route_template END,
            'status', status, 'latency_ms', latency_ms)
        FROM added;
    ELSIF TG_TABLE_NAME = 'console_actions' THEN
        INSERT INTO audit_export_events (source,tenant_id,row_key,recorded_at,metadata)
        SELECT 'console_actions',tenant_id,id::text,
            CASE WHEN TG_OP = 'INSERT' THEN at ELSE clock_timestamp() END,
            jsonb_build_object('phase',CASE WHEN TG_OP = 'INSERT' THEN 'attempt' ELSE 'finish' END,
                'auth_kind',auth_kind,'product',product,'outcome',outcome,'duration_ms',duration_ms,
                'action',CASE WHEN octet_length(action) <= 96 THEN action END)
        FROM added;
    ELSIF TG_TABLE_NAME = 'mcp_invocations' THEN
        INSERT INTO audit_export_events (source,tenant_id,row_key,recorded_at,metadata)
        SELECT 'mcp_invocations',tenant_id,invocation_id,admitted_at,jsonb_build_object(
            'tool', CASE WHEN octet_length(tool) <= 96 THEN tool END,
            'form', CASE WHEN form IN ('read','execute','recover') THEN form END)
        FROM added;
    ELSE
        INSERT INTO audit_export_events (source,tenant_id,row_key,recorded_at,metadata)
        SELECT 'audit_trace_reads',tenant_id,id::text,admitted_at,'{}'::jsonb FROM added;
    END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION audit_export_delete() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE k text;
BEGIN
    IF TG_TABLE_NAME = 'mcp_invocations' THEN
        k := OLD.invocation_id;
    ELSE
        k := OLD.id::text;
    END IF;
    UPDATE audit_export_events SET metadata = NULL, row_key = NULL
    WHERE source = TG_TABLE_NAME AND tenant_id = OLD.tenant_id AND row_key = k;
    RETURN OLD;
END
$$;

CREATE TRIGGER audit_export_interactions AFTER INSERT ON interactions
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();
CREATE TRIGGER audit_export_actions AFTER INSERT ON console_actions
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();
CREATE TRIGGER audit_export_finish AFTER UPDATE ON console_actions
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();
CREATE TRIGGER audit_export_invocations AFTER INSERT ON mcp_invocations
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();
CREATE TRIGGER audit_export_delete_interactions AFTER DELETE ON interactions
    FOR EACH ROW EXECUTE FUNCTION audit_export_delete();
CREATE TRIGGER audit_export_delete_actions AFTER DELETE ON console_actions
    FOR EACH ROW EXECUTE FUNCTION audit_export_delete();
CREATE TRIGGER audit_export_delete_invocations AFTER DELETE ON mcp_invocations
    FOR EACH ROW EXECUTE FUNCTION audit_export_delete();

DO $$
BEGIN
    IF to_regclass('audit_trace_reads') IS NOT NULL THEN
        CREATE TRIGGER audit_export_trace AFTER INSERT ON audit_trace_reads
            REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();
        CREATE TRIGGER audit_export_delete_trace AFTER DELETE ON audit_trace_reads
            FOR EACH ROW EXECUTE FUNCTION audit_export_delete();
    END IF;
END
$$;
