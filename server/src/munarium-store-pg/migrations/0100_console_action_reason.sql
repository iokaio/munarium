-- SPDX-License-Identifier: Apache-2.0
ALTER TABLE console_actions
    ADD COLUMN reason TEXT,
    DROP CONSTRAINT console_actions_decision_id_check,
    ADD CONSTRAINT console_actions_decision_id_check CHECK (length(decision_id) BETWEEN 1 AND 256);
