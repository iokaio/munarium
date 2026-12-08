-- SPDX-License-Identifier: Apache-2.0
-- Existing sessions retain their static credential bindings. The role column
-- is already unconstrained text and accepts the new 'view' role.
ALTER TABLE console_sessions
    ADD COLUMN auth_kind TEXT NOT NULL DEFAULT 'token',
    ADD COLUMN issuer TEXT,
    ADD COLUMN subject TEXT,
    ADD COLUMN display_name TEXT,
    ADD CONSTRAINT console_sessions_identity_check CHECK (
        (auth_kind = 'token' AND issuer IS NULL AND subject IS NULL AND display_name IS NULL)
        OR
        (auth_kind = 'proxy' AND role IN ('mgmt', 'view')
         AND issuer IS NOT NULL AND subject IS NOT NULL AND display_name IS NOT NULL
         AND credential_digest = '')
    );
