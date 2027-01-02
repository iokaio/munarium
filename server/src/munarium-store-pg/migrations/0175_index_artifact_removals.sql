-- SPDX-License-Identifier: Apache-2.0
-- 0175: the way of index files that nothing uses any more.
--
-- An artifact that is not used becomes `retired` and gets a row here, in the
-- same transaction. It never becomes usable again, and a build that replaces
-- it gets another id and path. A later transaction writes released_at, so
-- that time is after the commit that gave the files up. They stay for the
-- recovery window of the installation after it, because a database that is
-- restored to an earlier time still names them.
--
-- Additive. An older Server does not read this table. It refuses to use an
-- artifact that is `retired`.
CREATE TABLE index_artifact_removals (
    tenant_id        text NOT NULL,
    index_version_id text NOT NULL,
    artifact_id      text NOT NULL,
    -- Without credentials, as in index_artifacts.
    artifact_uri     text NOT NULL,
    bytes_len        bigint NOT NULL,
    added_at         timestamptz NOT NULL DEFAULT now(),
    released_at      timestamptz,
    -- A Server that removes the files, and until when.
    claimed_by       text,
    claimed_until    timestamptz,
    removed_at       timestamptz,
    -- Set after the path was looked at again, one recovery window later.
    closed_at        timestamptz,
    PRIMARY KEY (tenant_id, index_version_id, artifact_id),
    FOREIGN KEY (tenant_id, index_version_id, artifact_id)
        REFERENCES index_artifacts (tenant_id, index_version_id, artifact_id),
    CHECK (removed_at IS NULL OR released_at IS NOT NULL),
    CHECK (closed_at IS NULL OR removed_at IS NOT NULL)
);
CREATE INDEX index_artifact_removals_new
    ON index_artifact_removals (added_at) WHERE released_at IS NULL;
CREATE INDEX index_artifact_removals_due
    ON index_artifact_removals (released_at) WHERE released_at IS NOT NULL AND removed_at IS NULL;
CREATE INDEX index_artifact_removals_open
    ON index_artifact_removals (removed_at) WHERE removed_at IS NOT NULL AND closed_at IS NULL;

-- The search for unused files follows what is there, not the whole history.
-- `munarium-server migrate --prepare` can have made these four indexes before.
CREATE INDEX IF NOT EXISTS index_artifacts_kept
    ON index_artifacts (tenant_id, index_version_id) WHERE state <> 'retired';
CREATE INDEX IF NOT EXISTS index_versions_of_collection
    ON index_versions (tenant_id, collection_id, built_at) WHERE collection_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS index_build_attempts_open
    ON index_build_attempts (tenant_id, index_version_id) WHERE state IN ('running', 'sealed');
CREATE INDEX IF NOT EXISTS source_retention_holds
    ON source_retention (tenant_id, source_id) WHERE hold;
