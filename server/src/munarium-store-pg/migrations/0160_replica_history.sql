-- SPDX-License-Identifier: Apache-2.0
-- Empty until the operator enables physical standby reads. A promotion or
-- a reconciled restore invalidates every previously admitted position.
CREATE TABLE replica_history (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    system_id bigint NOT NULL,
    database_name text NOT NULL,
    database_oid bigint NOT NULL,
    timeline text NOT NULL,
    installation_id uuid NOT NULL,
    recovery_epoch bigint NOT NULL,
    marker uuid NOT NULL
);
