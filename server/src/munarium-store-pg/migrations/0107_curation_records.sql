-- SPDX-License-Identifier: Apache-2.0
-- Record ids are allocated under a tenant transaction lock. An id used by
-- a retained receipt must never be reused, even after its row is removed.
CREATE SEQUENCE curation_record_ids;
CREATE TABLE curation_records (
    tenant_id TEXT NOT NULL,
    id BIGINT NOT NULL,
    author TEXT NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT,
    ordinal INTEGER,
    collection_id TEXT,
    record JSONB NOT NULL,
    PRIMARY KEY (tenant_id, id),
    CHECK ((kind = 'query' AND session_id IS NOT NULL AND ordinal IS NOT NULL AND collection_id IS NULL)
        OR (kind = 'vocabulary' AND session_id IS NULL AND ordinal IS NULL AND collection_id IS NOT NULL))
);
CREATE INDEX curation_author ON curation_records (tenant_id, author);
CREATE INDEX curation_page ON curation_records (tenant_id, kind, id);
CREATE INDEX curation_turn ON curation_records (tenant_id, session_id, ordinal);
CREATE INDEX curation_collection ON curation_records (tenant_id, collection_id);
