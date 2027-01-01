-- SPDX-License-Identifier: Apache-2.0
-- A Server that executes a run holds a lease on it instead of a database
-- session. The token fences every write for the run, and a lease that is not
-- renewed ends by the database clock. Another Server may then continue a run
-- that is still 'running'. Runs of earlier versions have no lease and are
-- left as they are.
ALTER TABLE runbook_runs
    ADD COLUMN lease_owner TEXT,
    ADD COLUMN lease_token UUID,
    ADD COLUMN lease_until TIMESTAMPTZ,
    -- Leases that ended early since a step was last completed.
    ADD COLUMN interruptions INTEGER NOT NULL DEFAULT 0;

CREATE INDEX runbook_runs_lease_until ON runbook_runs (lease_until)
    WHERE lease_until IS NOT NULL;
