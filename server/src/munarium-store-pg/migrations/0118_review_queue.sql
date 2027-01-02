-- SPDX-License-Identifier: Apache-2.0
-- Each occurrence survives independently, even when the entire batch is identical.
-- Older replicas omit this column. PostgreSQL assigns their IDs as well.
--
-- `munarium-server migrate --prepare` can have made the column before. Then
-- old rows get their numbers from a sequence of their own, below those of new
-- rows, and a valid check makes a scan for NOT NULL unnecessary.
CREATE SEQUENCE IF NOT EXISTS gate_findings_finding_id_seq;
ALTER TABLE gate_findings ADD COLUMN IF NOT EXISTS finding_id BIGINT NOT NULL
    DEFAULT nextval('gate_findings_finding_id_seq');
ALTER SEQUENCE gate_findings_finding_id_seq OWNED BY gate_findings.finding_id;
DO $$
BEGIN
    IF EXISTS (SELECT FROM pg_constraint
                WHERE conrelid = 'gate_findings'::regclass
                  AND conname = 'gate_findings_prepared') THEN
        IF EXISTS (SELECT FROM pg_constraint
                    WHERE conrelid = 'gate_findings'::regclass
                      AND conname = 'gate_findings_prepared' AND NOT convalidated) THEN
            UPDATE gate_findings SET finding_id = nextval('gate_findings_prepared_seq')
             WHERE finding_id IS NULL;
        END IF;
        ALTER TABLE gate_findings ALTER COLUMN finding_id SET NOT NULL;
        ALTER TABLE gate_findings DROP CONSTRAINT gate_findings_prepared;
        DROP SEQUENCE gate_findings_prepared_seq;
    END IF;
END $$;
CREATE UNIQUE INDEX IF NOT EXISTS gate_finding_identity ON gate_findings(tenant_id, finding_id);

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
