-- SPDX-License-Identifier: Apache-2.0
-- Keep these headers separate for their entire lifetime. Older replicas
-- only look in bulk_uploads and would otherwise complete an empty list.
CREATE TABLE bulk_manifests (
    tenant_id TEXT NOT NULL,
    bulk_id TEXT NOT NULL,
    label TEXT,
    status TEXT NOT NULL DEFAULT 'collecting'
        CHECK (status IN ('collecting', 'open', 'completed', 'expired', 'cancelled')),
    total INTEGER NOT NULL CHECK (total BETWEEN 1 AND 1000000),
    received INTEGER NOT NULL DEFAULT 0 CHECK (received BETWEEN 0 AND total),
    next_part INTEGER NOT NULL DEFAULT 1,
    stored INTEGER NOT NULL DEFAULT 0 CHECK (stored >= 0),
    skipped_existing INTEGER NOT NULL DEFAULT 0 CHECK (skipped_existing >= 0),
    failed INTEGER NOT NULL DEFAULT 0 CHECK (failed >= 0),
    created_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at TIMESTAMPTZ NOT NULL DEFAULT now() + interval '7 days',
    sealed_at TIMESTAMPTZ,
    completed_at TIMESTAMPTZ,
    cleaned BOOLEAN NOT NULL DEFAULT false,
    PRIMARY KEY (tenant_id, bulk_id),
    CHECK (stored + skipped_existing + failed <= received),
    CHECK (sealed_at IS NULL OR received = total)
);

CREATE TABLE bulk_manifest_parts (
    tenant_id TEXT NOT NULL,
    bulk_id TEXT NOT NULL,
    part INTEGER NOT NULL,
    entries INTEGER NOT NULL,
    digest TEXT NOT NULL,
    PRIMARY KEY (tenant_id, bulk_id, part),
    FOREIGN KEY (tenant_id, bulk_id) REFERENCES bulk_manifests (tenant_id, bulk_id)
);

CREATE INDEX bulk_manifests_active ON bulk_manifests (tenant_id, expires_at)
    WHERE status IN ('collecting', 'open');
CREATE INDEX bulk_manifests_cleanup ON bulk_manifests (tenant_id, created_at)
    WHERE status IN ('cancelled', 'expired') AND sealed_at IS NULL AND NOT cleaned;

-- A page follows bytewise filename order regardless of database locale.
-- No existing session needs an entry in this index.
CREATE INDEX bulk_manifest_needed ON bulk_upload_files
    (tenant_id, bulk_id, filename COLLATE "C")
    WHERE bulk_id LIKE 'blkp-%' AND status IN ('pending','failed');
