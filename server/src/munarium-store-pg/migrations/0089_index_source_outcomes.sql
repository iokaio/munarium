-- SPDX-License-Identifier: Apache-2.0
-- Build-time coverage for exact-span indexes. Kept with the immutable version
-- even after the current source changes or the index's chunks are retired.
CREATE TABLE index_source_outcomes (
    tenant_id TEXT NOT NULL,
    index_version_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    source_path TEXT NOT NULL,
    extraction_status TEXT NOT NULL,
    extraction_method TEXT NOT NULL,
    extracted_text_sha256 BYTEA NOT NULL CHECK (octet_length(extracted_text_sha256) = 32),
    partial BOOLEAN NOT NULL,
    chunk_count BIGINT NOT NULL CHECK (chunk_count >= 0),
    located_count BIGINT NOT NULL CHECK (located_count BETWEEN 0 AND chunk_count),
    span_sha256 BYTEA NOT NULL CHECK (octet_length(span_sha256) = 32),
    extraction_gap TEXT,
    PRIMARY KEY (tenant_id, index_version_id, source_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE
);

-- Support a bounded, ordered scan of each pinned source's chunks during
-- verification, across both existing and future collection partitions.
CREATE INDEX index_chunks_source_coverage
    ON index_chunks (tenant_id, index_version_id, source_id, ordinal);
CREATE INDEX collection_chunks_source_coverage
    ON collection_chunks (tenant_id, index_version_id, source_id, ordinal);
