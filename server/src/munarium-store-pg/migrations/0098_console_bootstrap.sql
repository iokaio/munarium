-- SPDX-License-Identifier: Apache-2.0
-- A fixed tenant and primary key allow only one issuance per database.
CREATE TABLE console_bootstrap (
    tenant_id TEXT PRIMARY KEY CHECK (tenant_id = 'tenant-default'),
    token_hash TEXT NOT NULL,
    issued_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL CHECK (expires_at >= issued_at)
);

-- Preserve both published auth_kind constraints. Bootstrap uses the token
-- identity shape, and the extra fields distinguish its lifecycle and audit.
ALTER TABLE console_sessions ADD COLUMN bootstrap BOOLEAN CHECK (
    bootstrap IS NULL OR
    (bootstrap AND auth_kind = 'token' AND tenant_id = 'tenant-default' AND role = 'mgmt')
);

ALTER TABLE console_actions ADD COLUMN token_sign_in_kind TEXT CHECK (
    token_sign_in_kind IS NULL OR
    (auth_kind = 'token' AND token_sign_in_kind IN ('bootstrap', 'break-glass'))
);
