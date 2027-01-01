-- SPDX-License-Identifier: Apache-2.0
-- 0162: one Server at a time removes old records, in small batches.
--
-- cleanup_turns has one row for each kind of record. due_at is the time of
-- the next pass. While a Server removes records, holder names its turn and
-- due_at is the time when that turn expires, so another Server continues for
-- one that was lost.
--
-- Additive. An older Server does not read cleanup_turns. It goes on removing
-- idempotency records and command receipts by itself.
CREATE TABLE cleanup_turns (
    records text PRIMARY KEY,
    due_at  timestamptz NOT NULL,
    holder  text
) WITH (fillfactor = 50);

-- Receipts from before this migration count from now.
ALTER TABLE application_operations ADD COLUMN recorded_at timestamptz NOT NULL DEFAULT now();

-- A batch reads only the records that it removes.
CREATE INDEX idempotency_keys_age ON idempotency_keys (created_at);
CREATE INDEX access_tokens_age ON access_tokens (expires_at);
CREATE INDEX application_operations_age ON application_operations (recorded_at);
CREATE INDEX application_audit_age ON application_audit (recorded_at);
