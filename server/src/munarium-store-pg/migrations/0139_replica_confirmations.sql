-- SPDX-License-Identifier: Apache-2.0
-- 0139: the record of `munarium-server replicas confirm-stopped`.
--
-- A Server that stops in order removes its heartbeat itself. One that was
-- interrupted leaves it, and changes that every Server must support then wait
-- until 10 minutes have passed or an operator confirms that it has stopped.
-- Each confirmation removes the heartbeat and adds one row here, in the same
-- transaction. No row is changed or removed afterwards.
--
-- Additive: one new table.

CREATE TABLE server_replica_confirmations (
    confirmed_at   TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    confirmed_by   TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    replica_id     TEXT NOT NULL,
    instance_id    TEXT NOT NULL,
    version        TEXT NOT NULL,
    last_seen_at   TIMESTAMPTZ NOT NULL
);

CREATE INDEX server_replica_confirmations_time
    ON server_replica_confirmations (environment_id, confirmed_at);
