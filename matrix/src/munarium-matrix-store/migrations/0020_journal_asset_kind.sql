-- SPDX-License-Identifier: Apache-2.0
ALTER TABLE matrix.journal ADD COLUMN IF NOT EXISTS asset_kind TEXT;

CREATE INDEX IF NOT EXISTS idx_journal_apply_asset_kind
    ON matrix.journal (tenant_id, asset_ref, asset_kind)
    WHERE kind = 'apply' AND outcome = 'ok' AND asset_ref IS NOT NULL;
