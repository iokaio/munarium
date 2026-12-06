-- SPDX-License-Identifier: Apache-2.0
-- Companion vectors for non-legacy semantic spaces; existing 1024 vectors remain in migration 0080's table.
CREATE TABLE IF NOT EXISTS semantic_chunk_vectors_any (
    tenant_id        TEXT    NOT NULL,
    collection_id    TEXT    NOT NULL,
    index_version_id TEXT    NOT NULL,
    chunk_id         TEXT    NOT NULL,
    dims             INTEGER NOT NULL CHECK (dims BETWEEN 64 AND 4096 AND dims <> 1024),
    embedding        VECTOR  NOT NULL,
    PRIMARY KEY (tenant_id, index_version_id, chunk_id),
    CHECK (vector_dims(embedding) = dims)
);

CREATE INDEX IF NOT EXISTS semantic_chunk_vectors_any_collection_idx
    ON semantic_chunk_vectors_any (tenant_id, collection_id, index_version_id);
