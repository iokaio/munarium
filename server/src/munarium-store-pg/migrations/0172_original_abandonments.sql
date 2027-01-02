-- SPDX-License-Identifier: Apache-2.0
-- A failed comparison keeps the pause and the registration fence. The
-- interrupted ID may predate the first committed original_moves row.
CREATE TABLE original_abandonments (
    interrupted_id uuid PRIMARY KEY,
    replacement_id uuid NOT NULL UNIQUE CHECK (replacement_id <> interrupted_id),
    destination text NOT NULL,
    started_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    completed_at timestamptz,
    successor_id uuid CHECK (successor_id IS NULL OR completed_at IS NOT NULL)
);
CREATE UNIQUE INDEX one_original_recovery ON original_abandonments ((true))
    WHERE completed_at IS NULL;

-- Comparison may find bytes on a store that disappears before publication.
-- Only the pass that actually publishes the store settles those losses.
ALTER TABLE original_restore_records ADD COLUMN found_by uuid;
