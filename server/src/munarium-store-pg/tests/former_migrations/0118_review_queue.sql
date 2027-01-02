-- SPDX-License-Identifier: Apache-2.0
-- Each occurrence survives independently, even when the entire batch is identical.
-- Older replicas omit this column. PostgreSQL assigns their IDs as well.
ALTER TABLE gate_findings ADD COLUMN finding_id BIGSERIAL;
CREATE UNIQUE INDEX gate_finding_identity ON gate_findings(tenant_id, finding_id);

-- One stream per tenant and subject. A request key is unique across that
-- tenant's review streams. The record contains the action, never the subject.
CREATE TABLE review_actions (
    tenant_id TEXT NOT NULL,
    item TEXT NOT NULL,
    head BIGINT NOT NULL CHECK (head > 0),
    operation_key TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    record JSONB NOT NULL,
    PRIMARY KEY (tenant_id, item, head),
    UNIQUE (tenant_id, operation_key)
);

-- References in older curation records live in the typed JSON envelope.
CREATE INDEX curation_review_link ON curation_records
    (tenant_id, (COALESCE(record #>> '{content,answer,feedback,link,withdraws}',
                          record #>> '{content,vocabulary,link,withdraws}',
                          record #>> '{content,answer,feedback,link,corrects}',
                          record #>> '{content,vocabulary,link,corrects}')));
