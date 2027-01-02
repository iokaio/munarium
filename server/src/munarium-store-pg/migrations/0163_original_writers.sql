-- SPDX-License-Identifier: Apache-2.0
-- One gate per catalog. A new installation accepts writes immediately.
CREATE TABLE original_write_gate (
    singleton boolean PRIMARY KEY CHECK (singleton),
    pause_id uuid
);
INSERT INTO original_write_gate VALUES (true, NULL);

-- No session ownership: a transaction pool can lend each statement
-- a different backend. The UUID is never reused, even after a restart.
CREATE TABLE original_writers (
    writer_id uuid PRIMARY KEY,
    expires_at timestamptz NOT NULL
);
CREATE INDEX original_writers_expiry ON original_writers(expires_at);

-- Order an old Server joining against the operator's check of the fleet.
-- External writers without a heartbeat must also be stopped by the operator.
CREATE FUNCTION check_original_writer_version() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM original_write_gate
                   WHERE singleton AND pause_id IS NULL FOR SHARE) THEN
        RAISE EXCEPTION 'original writes paused: upgrade this Server before joining';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER original_writer_version BEFORE INSERT OR UPDATE ON server_replica_heartbeats
    FOR EACH ROW WHEN (NOT ('original-writers-v1'=ANY(NEW.capabilities)))
    EXECUTE FUNCTION check_original_writer_version();
