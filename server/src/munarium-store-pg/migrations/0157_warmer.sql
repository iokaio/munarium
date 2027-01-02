-- SPDX-License-Identifier: Apache-2.0
-- Existing reporters keep their own per-artifact timestamps. New reporters
-- confirm the set of resident artifacts under a fresh ID on each startup.
ALTER TABLE retrieval_node_snapshots
    ADD COLUMN residency_boot uuid,
    ADD COLUMN residency_confirmed_at timestamptz;
ALTER TABLE index_artifact_residency_snapshots ADD COLUMN residency_boot uuid;

-- Most sources have no denial. Start at the exceptions, not at each version's
-- complete list of sources.
CREATE INDEX source_retention_denied_idx
    ON source_retention (tenant_id, source_id) WHERE denied;
