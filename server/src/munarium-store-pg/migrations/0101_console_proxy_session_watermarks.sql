-- SPDX-License-Identifier: Apache-2.0
-- Keep the latest explicit session end independently of session pruning.
CREATE TABLE console_proxy_session_watermarks (
    tenant_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    ended_at TIMESTAMPTZ NOT NULL,
    signed_out BOOLEAN NOT NULL,
    PRIMARY KEY (tenant_id, issuer, subject)
);

INSERT INTO console_proxy_session_watermarks (tenant_id, issuer, subject, ended_at, signed_out)
SELECT DISTINCT ON (tenant_id, issuer, subject)
       tenant_id, issuer, subject, revoked_at, revoked_reason = 'sign-out'
  FROM console_sessions
 WHERE auth_kind = 'proxy' AND revoked_at IS NOT NULL
   AND revoked_reason IN ('sign-out', 'revoked')
 ORDER BY tenant_id, issuer, subject, revoked_at DESC, session_id DESC;
