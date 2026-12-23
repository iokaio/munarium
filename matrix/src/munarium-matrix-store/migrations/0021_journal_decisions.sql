-- SPDX-License-Identifier: Apache-2.0
ALTER TABLE matrix.journal
    ADD COLUMN decision_id TEXT,
    ADD COLUMN reason TEXT;
