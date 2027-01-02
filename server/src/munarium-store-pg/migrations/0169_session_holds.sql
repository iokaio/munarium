-- SPDX-License-Identifier: Apache-2.0
-- 0169: holds on sessions, and the ranges of turns that a retention has removed.
--
-- A session has at most one active hold. An ended one stays as a record.
CREATE TABLE session_holds (
    tenant_id  text        NOT NULL,
    hold_id    uuid        NOT NULL DEFAULT gen_random_uuid(),
    session_id text        NOT NULL,
    reason     text        NOT NULL,
    set_by     text        NOT NULL,
    set_at     timestamptz NOT NULL DEFAULT now(),
    end_reason text,
    ended_by   text,
    ended_at   timestamptz,
    PRIMARY KEY (tenant_id, hold_id),
    CHECK (num_nulls(end_reason, ended_by, ended_at) IN (0, 3))
);
CREATE UNIQUE INDEX session_holds_active ON session_holds (tenant_id, session_id)
    WHERE ended_at IS NULL;
CREATE INDEX session_holds_history ON session_holds (tenant_id, session_id, set_at);

-- One row for each range that may be removed. Its bounds are session IDs,
-- from_id is empty for the first range. ready_since is the time since which
-- every look found it removable. After removed_at its turns are gone.
-- The ranges hold the turns of all tenants.
CREATE TABLE session_range_removals (
    range_name  text        PRIMARY KEY,
    from_id     text        NOT NULL,
    to_id       text        NOT NULL,
    ready_since timestamptz NOT NULL DEFAULT now(),
    kept_days   integer     NOT NULL,
    removed_at  timestamptz
);
