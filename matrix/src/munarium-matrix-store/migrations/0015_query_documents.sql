-- SPDX-License-Identifier: Apache-2.0
-- A staged document survives an uncertain Server upload and is replayed with
-- its original bytes. The shared Server credential requires paths to be
-- reserved across Matrix tenants as well as document assets.
CREATE TABLE matrix.query_document_publications (
    tenant_id TEXT NOT NULL,
    path TEXT NOT NULL,
    document_ref TEXT NOT NULL,
    slice_date DATE NOT NULL,
    fingerprint TEXT NOT NULL,
    body BYTEA NOT NULL,
    metadata JSONB NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'published')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ,
    PRIMARY KEY (path)
);

CREATE INDEX query_document_publications_list
    ON matrix.query_document_publications (tenant_id, document_ref, slice_date);
