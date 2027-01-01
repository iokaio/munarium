-- SPDX-License-Identifier: Apache-2.0
-- An operator-created rehearsal never changes the serving backend.
CREATE TABLE original_moves (
    move_id uuid PRIMARY KEY,
    source_identity text NOT NULL,
    target_identity text NOT NULL UNIQUE,
    marker uuid NOT NULL DEFAULT gen_random_uuid(),
    initialized boolean NOT NULL DEFAULT false,
    phase text NOT NULL DEFAULT 'copying'
        CHECK (phase IN ('copying','verifying','blocked','verified')),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- The destination is a retention obligation even when PUT times out.
-- Keep the revision as values: returning to an earlier digest must not
-- revive its receipt. Each location requires separate retirement evidence.
CREATE TABLE original_move_locations (
    move_id uuid NOT NULL REFERENCES original_moves,
    tenant_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('source','evidence')),
    object_id text NOT NULL,
    location text NOT NULL CHECK (location IN ('source','target')),
    path text NOT NULL,
    bytes_len bigint NOT NULL CHECK (bytes_len >= 0),
    sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    media_type text NOT NULL,
    verified_pass uuid,
    purge_requested_at timestamptz,
    retired_at timestamptz,
    PRIMARY KEY (move_id,tenant_id,kind,object_id,location),
    UNIQUE (move_id,location,tenant_id,path)
);
CREATE INDEX original_move_outstanding ON original_move_locations
    (tenant_id,kind,object_id) WHERE retired_at IS NULL;

-- Also guard older binaries that know only their own store. Failure rolls
-- back PG cleanup and leaves the evidence row due for reconciliation.
CREATE FUNCTION original_move_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM original_move_locations
               WHERE tenant_id=NEW.tenant_id AND kind=TG_ARGV[0]
                 AND object_id=(to_jsonb(NEW)->>TG_ARGV[1]) AND retired_at IS NULL) THEN
        RAISE EXCEPTION 'original move cleanup pending' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER original_move_source_guard BEFORE UPDATE OF cleanup_state ON source_retention
    FOR EACH ROW WHEN (NEW.cleanup_state='completed')
    EXECUTE FUNCTION original_move_guard('source','source_id');
CREATE TRIGGER original_move_evidence_guard BEFORE UPDATE OF state,purged_at ON evidence_artifacts
    FOR EACH ROW WHEN (NEW.state='purged' OR NEW.purged_at IS NOT NULL)
    EXECUTE FUNCTION original_move_guard('evidence','evidence_id');
