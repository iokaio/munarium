-- SPDX-License-Identifier: Apache-2.0
ALTER TABLE matrix.sync_jobs ADD COLUMN is_query_document BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE matrix.sync_jobs ADD COLUMN refusal_json JSONB;
ALTER TABLE matrix.sync_jobs ADD CONSTRAINT sync_job_one_document_kind
    CHECK (NOT (is_document AND is_query_document));
CREATE INDEX sync_jobs_query_document_status
    ON matrix.sync_jobs (tenant_id, source_name, entity, created_at DESC)
    WHERE is_query_document;
