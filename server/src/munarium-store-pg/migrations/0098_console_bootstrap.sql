-- SPDX-License-Identifier: Apache-2.0
-- A fixed tenant and primary key allow only one issuance per database.
CREATE TABLE console_bootstrap (
    tenant_id TEXT PRIMARY KEY CHECK (tenant_id = 'tenant-default'),
    token_hash TEXT NOT NULL,
    issued_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL CHECK (expires_at >= issued_at)
);

ALTER TABLE console_sessions DROP CONSTRAINT console_sessions_identity_check;
ALTER TABLE console_sessions ADD CONSTRAINT console_sessions_identity_check CHECK (
    (auth_kind IN ('token', 'bootstrap') AND issuer IS NULL AND subject IS NULL AND display_name IS NULL)
    OR
    (auth_kind = 'proxy' AND role IN ('mgmt', 'view')
     AND issuer IS NOT NULL AND subject IS NOT NULL AND display_name IS NOT NULL
     AND credential_digest = '')
);

ALTER TABLE console_actions DROP CONSTRAINT console_actions_auth_kind_check;
ALTER TABLE console_actions ADD CONSTRAINT console_actions_auth_kind_check
    CHECK (auth_kind IN ('token', 'bootstrap', 'break-glass', 'proxy'));
