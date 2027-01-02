-- SPDX-License-Identifier: Apache-2.0
-- All identifiers below are public handles. Only the digest of a random key is retained.
CREATE TABLE application_registrations (
    tenant_id TEXT NOT NULL,
    application_id TEXT NOT NULL,
    created_by TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    state TEXT NOT NULL DEFAULT 'active' CHECK (state IN ('active','suspended','revoked')),
    registration JSONB NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, application_id)
);

CREATE TABLE application_keys (
    tenant_id TEXT NOT NULL,
    application_id TEXT NOT NULL,
    key_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    revoked_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, application_id, key_id),
    FOREIGN KEY (tenant_id, application_id) REFERENCES application_registrations
);

CREATE TABLE application_operations (
    tenant_id TEXT NOT NULL,
    actor TEXT NOT NULL,
    operation_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    receipt JSONB NOT NULL,
    PRIMARY KEY (tenant_id, actor, operation_id)
);

CREATE TABLE application_audit (
    tenant_id TEXT NOT NULL,
    application_id TEXT NOT NULL,
    revision BIGINT NOT NULL,
    key_id TEXT,
    jti TEXT,
    signing_id TEXT,
    actor TEXT NOT NULL,
    event TEXT NOT NULL,
    operation_id TEXT,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    refusal_window TIMESTAMPTZ,
    attempt_count BIGINT NOT NULL DEFAULT 1 CHECK (attempt_count > 0)
);
CREATE INDEX application_audit_history ON application_audit (tenant_id, application_id, recorded_at);

-- Only failed proofs and refused token uses have a window. The sampled
-- key handle and revision never partition a counter.
CREATE UNIQUE INDEX application_audit_failed_proofs
    ON application_audit (tenant_id, application_id, event, refusal_window)
    WHERE jti IS NULL AND refusal_window IS NOT NULL;
CREATE UNIQUE INDEX application_audit_refused_tokens
    ON application_audit (tenant_id, jti, event, refusal_window)
    WHERE jti IS NOT NULL AND refusal_window IS NOT NULL;

-- `munarium-server migrate --prepare` can have made parts of this before.
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS application_id TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS application_revision BIGINT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS application_key_id TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS signing_id TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS application_ttl BIGINT;
