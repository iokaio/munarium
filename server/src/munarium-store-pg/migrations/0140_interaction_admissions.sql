-- SPDX-License-Identifier: Apache-2.0
-- An admission survives a crash during an operation. It is removed by the
-- same statement that inserts the outcome, never by a timeout.
CREATE TABLE interaction_admissions (
    tenant_id text NOT NULL,
    id text NOT NULL,
    created_at timestamptz NOT NULL,
    uid text NOT NULL,
    request_id text NOT NULL,
    plane text NOT NULL,
    method text NOT NULL,
    instance_id text NOT NULL,
    PRIMARY KEY (tenant_id, id, created_at)
);

-- Completed counts, export, billing and the historical table remain separate
-- from outstanding admissions. An unknown outcome has no status or latency.
CREATE VIEW audit_interactions AS
SELECT tenant_id, id, uid, session_id, request_id, plane, method, runbook_ref,
       token_jti, status, latency_ms, request, response, created_at
FROM interactions
UNION ALL
SELECT tenant_id, id, uid, NULL, request_id, plane, method, NULL,
       NULL, NULL, NULL, NULL, NULL, created_at
FROM interaction_admissions;
