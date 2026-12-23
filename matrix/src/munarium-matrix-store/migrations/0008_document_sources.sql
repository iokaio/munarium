-- SPDX-License-Identifier: Apache-2.0

ALTER TABLE matrix.sync_jobs ADD COLUMN is_document BOOLEAN NOT NULL DEFAULT false;

CREATE TABLE matrix.document_source_cursors (
    tenant_id TEXT NOT NULL,
    asset_ref TEXT NOT NULL,
    cursor TEXT,
    items BIGINT NOT NULL DEFAULT 0,
    bytes BIGINT NOT NULL DEFAULT 0,
    skips JSONB NOT NULL DEFAULT '{}',
    latest_modified_at TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, asset_ref)
);

CREATE TABLE matrix.document_source_items (
    tenant_id TEXT NOT NULL,
    asset_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    path TEXT NOT NULL,
    version TEXT NOT NULL,
    content_hash TEXT,
    mapped_class TEXT,
    server_path TEXT,
    generation BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, asset_ref, item_id),
    FOREIGN KEY (tenant_id, asset_ref)
        REFERENCES matrix.document_source_cursors (tenant_id, asset_ref),
    CHECK ((content_hash IS NULL) = (mapped_class IS NULL)),
    CHECK ((content_hash IS NULL) = (server_path IS NULL))
);

CREATE TABLE matrix.document_source_denials (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    asset_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('deleted', 'acl_removed', 'moved')),
    mapped_class TEXT,
    server_path TEXT,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    acknowledged_at TIMESTAMPTZ,
    FOREIGN KEY (tenant_id, asset_ref)
        REFERENCES matrix.document_source_cursors (tenant_id, asset_ref)
);

CREATE INDEX document_source_pending_denials
    ON matrix.document_source_denials (tenant_id, id)
    WHERE acknowledged_at IS NULL;
