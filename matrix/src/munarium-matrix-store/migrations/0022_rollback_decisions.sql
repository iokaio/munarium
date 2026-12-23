-- SPDX-License-Identifier: Apache-2.0
CREATE TABLE matrix.rollback_decisions (
    tenant_id TEXT NOT NULL,
    mapping_name TEXT NOT NULL,
    promoted_at TIMESTAMPTZ NOT NULL,
    decision_id TEXT NOT NULL,
    proposal_keys TEXT[] NOT NULL,
    result JSONB,
    lease_token TEXT,
    lease_until TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, mapping_name, promoted_at),
    FOREIGN KEY (tenant_id, mapping_name, promoted_at)
        REFERENCES matrix.mapping_promotions (tenant_id, mapping_name, promoted_at)
);
