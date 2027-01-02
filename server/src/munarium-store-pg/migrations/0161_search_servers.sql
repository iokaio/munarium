-- SPDX-License-Identifier: Apache-2.0
-- Search Servers report what they do and where they run. A Server from
-- before this migration holds its own indexes, which is the default.
ALTER TABLE retrieval_node_snapshots
    ADD COLUMN server_role TEXT NOT NULL DEFAULT 'combined'
        CHECK (server_role IN ('combined', 'serving', 'search')),
    ADD COLUMN zone TEXT;

-- At most one version of a scope waits until every live search Server has it
-- open. `activate` false: an operator only asked to have it opened.
CREATE TABLE index_version_waits (
    tenant_id        TEXT NOT NULL,
    scope_kind       TEXT NOT NULL CHECK (scope_kind IN ('collection', 'shape')),
    scope_id         TEXT NOT NULL,
    environment_id   TEXT NOT NULL,
    index_version_id TEXT NOT NULL,
    -- The version in use when the change was asked for. Another one since then
    -- ends the wait.
    expected_active  TEXT,
    activate         BOOLEAN NOT NULL,
    -- How many search Servers the asking Server names.
    listed           INTEGER NOT NULL CHECK (listed >= 0),
    requested_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, scope_kind, scope_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX index_version_waits_version
    ON index_version_waits (tenant_id, index_version_id);
