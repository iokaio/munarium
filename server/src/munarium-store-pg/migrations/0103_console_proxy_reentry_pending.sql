-- SPDX-License-Identifier: Apache-2.0
-- Keep the latest end for audit while tracking whether it still blocks sign-in.
ALTER TABLE console_proxy_session_watermarks
    ADD COLUMN reentry_pending BOOLEAN NOT NULL DEFAULT TRUE;
