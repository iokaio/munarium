-- SPDX-License-Identifier: Apache-2.0
-- Store digests of state and the independent browser binding. Clear the
-- nonce and PKCE verifier together on use. Never store provider tokens.
CREATE TABLE console_oidc_attempts (
    state_hash TEXT PRIMARY KEY,
    browser_hash TEXT NOT NULL,
    registration TEXT NOT NULL,
    nonce TEXT,
    verifier TEXT,
    page TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL DEFAULT (clock_timestamp() + INTERVAL '5 minutes'),
    CHECK ((nonce IS NULL) = (verifier IS NULL))
);

-- Every attempt has the same lifetime, so expiry also orders admission.
CREATE INDEX console_oidc_attempts_expiry ON console_oidc_attempts (expires_at, state_hash);

-- Keep the published session and action rows and their constraints intact.
-- Both OIDC paths have the proxy identity shape. These child rows distinguish
-- a direct sign-in, and follow the session and audit retention policies.
CREATE TABLE console_oidc_identities (
    session_id TEXT PRIMARY KEY REFERENCES console_sessions(session_id) ON DELETE CASCADE,
    mapping_inputs JSONB NOT NULL
);

CREATE TABLE console_oidc_actions (
    tenant_id TEXT NOT NULL,
    id UUID NOT NULL,
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, id) REFERENCES console_actions(tenant_id, id) ON DELETE CASCADE
);
