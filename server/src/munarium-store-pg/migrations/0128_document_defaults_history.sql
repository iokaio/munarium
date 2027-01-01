-- SPDX-License-Identifier: Apache-2.0
-- Null is an older or incomplete heartbeat. Never infer readiness from it.
ALTER TABLE server_replica_heartbeats
    ADD COLUMN document_pool_bytes BIGINT,
    ADD COLUMN document_worker_bytes BIGINT,
    ADD COLUMN document_worker_identity TEXT,
    ADD COLUMN document_next_identity TEXT,
    ADD COLUMN running_larger_cache BOOLEAN,
    ADD COLUMN running_larger_workers BOOLEAN;

-- Both choices are one-way. A fresh installation has no acceptance to audit.
CREATE TABLE document_defaults_history (
    switch_name TEXT PRIMARY KEY CHECK (switch_name IN ('larger_cache', 'larger_workers')),
    accepted_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    database_role TEXT NOT NULL DEFAULT current_user,
    operator_label TEXT NOT NULL CHECK (length(operator_label) BETWEEN 1 AND 200),
    review_sha256 TEXT NOT NULL,
    reviewed_effect JSONB NOT NULL
);
