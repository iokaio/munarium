-- SPDX-License-Identifier: Apache-2.0
-- NULL is a replica without a collection policy file, including older replicas.
ALTER TABLE server_replica_heartbeats
    ADD COLUMN mcp_set_policy_sha256 text
    CHECK (mcp_set_policy_sha256 ~ '^[0-9a-f]{64}$');

-- Read the newest work groups for one tenant in cursor order.
-- `munarium-server migrate --prepare` can have made parts of this before.
CREATE INDEX IF NOT EXISTS runbook_runs_tenant_created ON runbook_runs (tenant_id, created_at DESC);
CREATE INDEX IF NOT EXISTS index_build_jobs_tenant_updated ON index_build_jobs (tenant_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS command_receipts_unresolved_time ON command_receipts (tenant_id, created_at DESC)
    WHERE state = 'unresolved';
CREATE INDEX IF NOT EXISTS mcp_operations_unsettled_time ON mcp_operations (tenant_id, created_at DESC)
    WHERE state IN ('unknown', 'pending');
