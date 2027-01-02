-- SPDX-License-Identifier: Apache-2.0
-- The generation is per writer lifetime. An expired heartbeat with no
-- closing write leaves a visible uncertainty interval in the audit view.
CREATE TABLE audit_writer_generations (
    generation uuid PRIMARY KEY,
    started_at timestamptz NOT NULL,
    flushed_at timestamptz NOT NULL,
    finished_at timestamptz,
    expired_at timestamptz,
    uncertain_from timestamptz,
    uncertain_until timestamptz
);
CREATE TABLE audit_refusals (
    generation uuid NOT NULL REFERENCES audit_writer_generations(generation),
    tenant_id text NOT NULL,
    reason text NOT NULL,
    minute timestamptz NOT NULL,
    refused bigint NOT NULL CHECK (refused >= 0),
    PRIMARY KEY (generation,tenant_id,reason,minute)
);
CREATE INDEX ON audit_refusals (tenant_id,minute DESC);

CREATE INDEX audit_writer_open ON audit_writer_generations (flushed_at)
    WHERE finished_at IS NULL AND expired_at IS NULL;
CREATE INDEX audit_writer_uncertain ON audit_writer_generations (uncertain_from)
    WHERE uncertain_from IS NOT NULL;
