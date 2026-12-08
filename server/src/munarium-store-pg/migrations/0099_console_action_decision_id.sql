-- SPDX-License-Identifier: Apache-2.0
ALTER TABLE console_actions
    ADD COLUMN decision_id TEXT CHECK (length(decision_id) BETWEEN 1 AND 128);
