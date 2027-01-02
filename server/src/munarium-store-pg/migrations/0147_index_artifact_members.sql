-- SPDX-License-Identifier: Apache-2.0
-- The other artifacts of an index whose newest artifact, the head, holds only
-- some of the passages. The head's own list is what a reader follows. These
-- rows let one query find the parts' locations, and their foreign keys keep a
-- part for as long as a head names it.
CREATE TABLE index_artifact_members (
    tenant_id             text NOT NULL,
    index_version_id      text NOT NULL,
    artifact_id           text NOT NULL,
    part_no               integer NOT NULL CHECK (part_no > 0),
    part_index_version_id text NOT NULL,
    part_artifact_id      text NOT NULL,
    PRIMARY KEY (tenant_id, index_version_id, artifact_id, part_no),
    FOREIGN KEY (tenant_id, index_version_id, artifact_id)
        REFERENCES index_artifacts (tenant_id, index_version_id, artifact_id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, part_index_version_id, part_artifact_id)
        REFERENCES index_artifacts (tenant_id, index_version_id, artifact_id)
);

CREATE INDEX index_artifact_members_part
    ON index_artifact_members (tenant_id, part_index_version_id, part_artifact_id);
