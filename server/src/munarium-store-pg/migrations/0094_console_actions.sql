-- SPDX-License-Identifier: Apache-2.0
CREATE TABLE console_actions (
    tenant_id TEXT NOT NULL,
    id UUID NOT NULL,
    at TIMESTAMPTZ NOT NULL,
    instance_id TEXT NOT NULL,
    session_id TEXT,
    auth_kind TEXT NOT NULL CHECK (auth_kind IN ('token', 'proxy')),
    issuer TEXT,
    subject TEXT,
    display_name TEXT,
    product TEXT NOT NULL CHECK (product IN ('server', 'matrix', 'inference')),
    action TEXT NOT NULL,
    target TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN ('unknown', 'ok', 'refused', 'unreachable', 'failed')),
    refusal_code TEXT,
    detail TEXT CHECK (length(detail) <= 512),
    duration_ms BIGINT CHECK (duration_ms >= 0),
    PRIMARY KEY (tenant_id, id)
);

CREATE INDEX console_actions_tenant_at_idx ON console_actions (tenant_id, at DESC, id DESC);
