-- SPDX-License-Identifier: Apache-2.0
-- 0105 (Server 1.7.0-B5, UX13): link evidence_access rows to the originating
-- MCP invocation and record the verified CSV row total when a row page is
-- delivered within the MCP reply bound. Both columns are nullable with no
-- default or foreign key so historical rows, rolling-upgrade rows and native
-- reads remain NULL and intact.

ALTER TABLE evidence_access
    ADD COLUMN IF NOT EXISTS mcp_invocation_id TEXT;

ALTER TABLE mcp_invocations
    ADD COLUMN IF NOT EXISTS evidence_table_rows BIGINT;
