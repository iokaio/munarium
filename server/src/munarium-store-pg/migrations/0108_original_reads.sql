-- SPDX-License-Identifier: Apache-2.0
-- Record authorization before a verified stream is returned. Delivery and
-- cancellation byte counts belong to the transport interaction log.
CREATE TABLE original_reads (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    tenant_id TEXT NOT NULL,
    uid TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    index_version TEXT NOT NULL,
    source_id TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    publication_id TEXT,
    requested_range TEXT,
    outcome TEXT NOT NULL
);
CREATE INDEX original_reads_by_source ON original_reads (tenant_id, source_id, recorded_at);
