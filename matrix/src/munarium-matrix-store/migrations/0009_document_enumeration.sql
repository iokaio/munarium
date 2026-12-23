-- SPDX-License-Identifier: Apache-2.0

-- Bind the checkpoint to the verified scope and track one resumable pass.
-- A null scope on a pre-existing checkpoint is adopted on its next sync.
ALTER TABLE matrix.document_source_cursors
    ADD COLUMN scope_id TEXT,
    ADD COLUMN enumeration_id TEXT,
    ADD COLUMN enumeration_epoch BIGINT NOT NULL DEFAULT 0,
    ADD CONSTRAINT document_sources_scoped_pass
        CHECK (enumeration_id IS NULL OR (scope_id IS NOT NULL AND enumeration_epoch > 0));

-- Retain the item's identity and upload generation after deletion. An item
-- without a digest must be observed again before it can be skipped unchanged.
ALTER TABLE matrix.document_source_items
    ADD COLUMN principal_digest TEXT,
    ADD COLUMN seen_epoch BIGINT,
    ADD COLUMN present BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN provenance JSONB;

-- Use byte order for exact paths and ranges of slash-separated descendants.
CREATE INDEX document_source_present_path
    ON matrix.document_source_items (tenant_id, asset_ref, path COLLATE "C") WHERE present;
