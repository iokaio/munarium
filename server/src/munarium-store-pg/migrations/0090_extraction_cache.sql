-- SPDX-License-Identifier: Apache-2.0
-- Rebuildable PostgreSQL source derivatives. These rows own no evidence or pins.
CREATE TABLE extraction_cache (
    tenant_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    content_sha256 BYTEA NOT NULL CHECK (octet_length(content_sha256) = 32),
    descriptor_sha256 BYTEA NOT NULL CHECK (octet_length(descriptor_sha256) = 32),
    text_bytes BYTEA NOT NULL CHECK (octet_length(text_bytes) <= 16777216),
    coordinates BYTEA NOT NULL CHECK (octet_length(coordinates) <= 1048576),
    PRIMARY KEY (tenant_id, collection_id, content_sha256, descriptor_sha256),
    FOREIGN KEY (tenant_id, collection_id) REFERENCES collections (tenant_id, id) ON DELETE CASCADE
);

-- Remember every source that admitted or reused an entry, including earlier revisions.
CREATE TABLE extraction_cache_sources (
    tenant_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    content_sha256 BYTEA NOT NULL,
    descriptor_sha256 BYTEA NOT NULL,
    PRIMARY KEY (tenant_id, source_id, collection_id, content_sha256, descriptor_sha256),
    FOREIGN KEY (tenant_id, collection_id, content_sha256, descriptor_sha256)
        REFERENCES extraction_cache ON DELETE CASCADE
);

CREATE INDEX extraction_cache_sources_entry ON extraction_cache_sources
    (tenant_id, collection_id, content_sha256, descriptor_sha256);
