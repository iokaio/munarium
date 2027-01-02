-- SPDX-License-Identifier: Apache-2.0
-- 0184: the console lists the newest findings of a tenant first, also of one
-- severity and of the rules of gates or of Matrix. Without these indexes, each
-- page reads all findings of the tenant.
--
-- The page without a severity reads the newest of each severity, so it needs
-- no index of all findings in the order of time.
--
-- `munarium-server migrate --prepare` can have built them before.
--
-- Additive. An older Server does not depend on them.
CREATE INDEX IF NOT EXISTS gate_findings_severity_time
    ON gate_findings (tenant_id, severity, recorded_at, seq);
CREATE INDEX IF NOT EXISTS gate_findings_gate_time
    ON gate_findings (tenant_id, severity, recorded_at, seq) WHERE rule_id LIKE 'gate.%';
CREATE INDEX IF NOT EXISTS gate_findings_matrix_time
    ON gate_findings (tenant_id, severity, recorded_at, seq) WHERE rule_id LIKE 'matrix.%';
