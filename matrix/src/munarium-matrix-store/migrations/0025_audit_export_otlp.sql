-- SPDX-License-Identifier: Apache-2.0
-- Count definitely rejected journal records until the next durable batch.
ALTER TABLE matrix.audit_export_destinations ADD COLUMN rejected bigint NOT NULL DEFAULT 0;
