-- SPDX-License-Identifier: Apache-2.0
-- The group of a search Server and each list of groups that it knows, as
-- 'name:digest'. Without them it holds every index.
ALTER TABLE retrieval_node_snapshots
    ADD COLUMN search_group TEXT,
    ADD COLUMN search_lists TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN l1_largest_bytes BIGINT;

-- Why a version that waited can no longer become active. The wait has ended
-- then. The row stays for the report until the next change of its scope.
ALTER TABLE index_version_waits ADD COLUMN ended_because TEXT;
