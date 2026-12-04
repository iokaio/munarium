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
    PRIMARY KEY (tenant_id, index_version_id, source_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE
);
