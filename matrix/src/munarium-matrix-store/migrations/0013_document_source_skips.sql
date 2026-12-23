-- SPDX-License-Identifier: Apache-2.0

-- Per-item diagnostics remain tenant-scoped and follow the same enumeration
-- epoch as the corresponding document-source checkpoint.
CREATE TABLE matrix.document_source_skips (
    tenant_id TEXT NOT NULL,
    asset_ref TEXT NOT NULL,
    item_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    observed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    seen_epoch BIGINT NOT NULL,
    PRIMARY KEY (tenant_id, asset_ref, item_id),
    FOREIGN KEY (tenant_id, asset_ref)
        REFERENCES matrix.document_source_cursors (tenant_id, asset_ref)
);
