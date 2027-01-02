-- SPDX-License-Identifier: Apache-2.0
-- A replica can use its local mapping only while this revision is current.
CREATE TABLE application_grant_policies (
    tenant_id TEXT PRIMARY KEY,
    revision BIGINT NOT NULL CHECK (revision > 0),
    digest TEXT NOT NULL
);

-- A grant is an issuance, with the same tenant key, revocation and expiry.
-- UID identifies the application-specific principal, never the account owner.
-- `munarium-server migrate --prepare` can have made parts of this before.
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_kind TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_subject TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_issuer TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_owner TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_purpose TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_rule TEXT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_revision BIGINT;
ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS grant_proof_digest TEXT;
CREATE UNIQUE INDEX IF NOT EXISTS access_tokens_consumed_assertion
    ON access_tokens(grant_proof_digest) WHERE grant_proof_digest IS NOT NULL;
CREATE INDEX IF NOT EXISTS access_tokens_own_grants
    ON access_tokens(tenant_id, application_id, jti) WHERE grant_kind IS NOT NULL;

ALTER TABLE application_audit ADD COLUMN request_id TEXT;
ALTER TABLE application_audit ADD COLUMN grant_subject TEXT;
ALTER TABLE interactions ADD COLUMN application_id TEXT;
ALTER TABLE interactions ADD COLUMN grant_subject TEXT;
ALTER TABLE session_turns ADD COLUMN application_jti TEXT;
