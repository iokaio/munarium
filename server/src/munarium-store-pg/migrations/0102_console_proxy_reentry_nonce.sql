-- SPDX-License-Identifier: Apache-2.0
-- Preserve explicit session ends from 0101 across the change to one-time
-- OIDC nonces. The ID token's issue time is no longer used for re-entry.
ALTER TABLE console_proxy_session_watermarks
    ADD COLUMN reentry_nonce TEXT NOT NULL
    DEFAULT ('mcs-' || replace(gen_random_uuid()::text, '-', ''));
