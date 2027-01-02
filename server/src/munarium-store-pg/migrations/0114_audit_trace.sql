-- SPDX-License-Identifier: Apache-2.0
-- Keep the admitting call when the operation key expires. Historical rows
-- are not backfilled. The client name is self-reported MCP metadata.
ALTER TABLE session_turns ADD COLUMN mcp_invocation_id TEXT;
ALTER TABLE mcp_invocations ADD COLUMN client_name TEXT;
-- `munarium-server migrate --prepare` can have made parts of this before.
CREATE INDEX IF NOT EXISTS mcp_operations_turn ON mcp_operations (tenant_id,session_id,turn_ordinal)
    WHERE turn_ordinal IS NOT NULL;
CREATE TABLE audit_trace_reads (
    tenant_id TEXT NOT NULL,
    id BIGINT GENERATED ALWAYS AS IDENTITY,
    uid TEXT NOT NULL,
    token_jti TEXT,
    session_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    admitted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,id)
);
