-- SPDX-License-Identifier: Apache-2.0
-- The cursor is a transaction id and a position within that transaction.
-- The identity alone cannot order concurrent commits.
CREATE TABLE matrix.audit_export_events (
    writer bigint NOT NULL DEFAULT pg_current_xact_id()::text::bigint,
    serial bigint GENERATED ALWAYS AS IDENTITY,
    recorded_at timestamptz NOT NULL,
    indexed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    tenant_id text,
    journal_id text,
    destination text,
    metadata jsonb,
    PRIMARY KEY (writer, serial)
);
CREATE INDEX audit_export_age ON matrix.audit_export_events(indexed_at);
CREATE INDEX audit_export_origin ON matrix.audit_export_events(journal_id)
    WHERE journal_id IS NOT NULL;

-- Keep expiry accounting independent of the row locked by a sender.
CREATE TABLE matrix.audit_export_registrations (
    name text PRIMARY KEY,
    definition text NOT NULL,
    first_serial bigint NOT NULL DEFAULT nextval('matrix.audit_export_events_serial_seq'),
    tenants text[],
    configured_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expired_count bigint NOT NULL DEFAULT 0
);
CREATE TABLE matrix.audit_export_destinations (
    name text PRIMARY KEY,
    writer bigint NOT NULL DEFAULT 0,
    serial bigint NOT NULL DEFAULT 0,
    number bigint NOT NULL DEFAULT 0,
    previous text NOT NULL DEFAULT repeat('0',64),
    pending bytea CHECK (octet_length(pending) <= 262144),
    pending_hash text,
    oldest timestamptz,
    last_success timestamptz,
    failure text,
    attempts integer NOT NULL DEFAULT 0,
    retry_at timestamptz,
    CHECK ((pending IS NULL) = (pending_hash IS NULL))
);

CREATE FUNCTION matrix.audit_export_capture() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM matrix.audit_export_registrations
                   WHERE configured_at > statement_timestamp() - interval '30 days') THEN
        RETURN NULL;
    END IF;
    INSERT INTO matrix.audit_export_events(tenant_id, journal_id, recorded_at, metadata)
    SELECT tenant_id, id, created_at, jsonb_strip_nulls(jsonb_build_object(
        'kind', CASE WHEN kind IN (
            'execute','sync','mapping','apply','verify','introspect','probe','reveal',
            'reconcile','planner_ask','whoami','promote','demote','rollback','schedule_sync',
            'schedule_reconcile','ack_document_denial','document_sync','enqueue_document_sync',
            'enqueue_query_document','reset_document_pass'
        ) THEN kind ELSE 'unlisted' END,
        'outcome', CASE WHEN outcome IN ('ok','refused','failed','error') THEN outcome ELSE 'unlisted' END,
        'via', CASE WHEN via IN ('api','admin-ui','scheduler','mxctl','grpc','mcp','rest','server-console')
                    THEN via WHEN via IS NOT NULL THEN 'unlisted' END,
        'class', CASE WHEN refusal_class IN (
            'not_covered','unavailable','denied','incomplete','invalid','exhausted'
        ) THEN refusal_class END,
        'redacted', redacted, 'rows_out', rows_out, 'bytes_out', bytes_out,
        'duration_ms', duration_ms, 'source_ms', source_ms, 'seal_ms', seal_ms
    )) FROM added;
    RETURN NULL;
END $$;
CREATE TRIGGER audit_export_capture AFTER INSERT ON matrix.journal
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT
    EXECUTE FUNCTION matrix.audit_export_capture();

CREATE FUNCTION matrix.audit_export_forget() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE matrix.audit_export_events SET metadata = NULL, journal_id = NULL
    WHERE journal_id = OLD.id AND tenant_id = OLD.tenant_id;
    RETURN NULL;
END $$;
CREATE TRIGGER audit_export_forget AFTER DELETE ON matrix.journal
    FOR EACH ROW EXECUTE FUNCTION matrix.audit_export_forget();
