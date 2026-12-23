-- SPDX-License-Identifier: Apache-2.0
CREATE INDEX IF NOT EXISTS idx_journal_asset
    ON matrix.journal (tenant_id, asset_ref, created_at DESC)
    WHERE asset_ref IS NOT NULL;
