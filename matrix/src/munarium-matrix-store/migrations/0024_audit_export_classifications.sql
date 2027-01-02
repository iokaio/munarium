-- SPDX-License-Identifier: Apache-2.0
-- Preserve the operation on management refusals and the shared console route.
CREATE OR REPLACE FUNCTION matrix.audit_export_capture() RETURNS trigger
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
            'enqueue_query_document','reset_document_pass',
            'query_document_run','read_journal','read_document_pass',
            'read_document_status','read_document_skips','read_document_denials',
            'read_effective_config','read_job','read_jobs',
            'read_report_activity','read_report_budgets','read_report_checkpoints',
            'read_report_drift','read_report_queues','read_report_refusals',
            'read_report_sync_runs','read_report_verifications'
        ) THEN kind ELSE 'unlisted' END,
        'outcome', CASE WHEN outcome IN ('ok','refused','failed','error') THEN outcome ELSE 'unlisted' END,
        'via', CASE WHEN via IN ('api','admin-ui','scheduler','mxctl','grpc','mcp','rest','server-console',
                            'server-console-shared')
                    THEN via WHEN via IS NOT NULL THEN 'unlisted' END,
        'class', CASE WHEN refusal_class IN (
            'not_covered','unavailable','denied','incomplete','invalid','exhausted'
        ) THEN refusal_class END,
        'redacted', redacted, 'rows_out', rows_out, 'bytes_out', bytes_out,
        'duration_ms', duration_ms, 'source_ms', source_ms, 'seal_ms', seal_ms
    )) FROM added;
    RETURN NULL;
END $$;
