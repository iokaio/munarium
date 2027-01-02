-- SPDX-License-Identifier: Apache-2.0
-- One switch at a time per catalog. The ordinary installation has no
-- active store constraint until the operator starts its first live move.
CREATE TABLE original_switches (
    move_id uuid PRIMARY KEY REFERENCES original_moves,
    source_backend text NOT NULL,
    target_backend text NOT NULL,
    phase text NOT NULL CHECK (phase IN ('copy','prepared','forward','rollback','cancelling','active','aborted')),
    owner_id uuid,
    owner_until timestamptz,
    recovery_seconds bigint NOT NULL CHECK (recovery_seconds > 0),
    closed_at timestamptz,
    CHECK ((owner_id IS NULL) = (owner_until IS NULL))
);
ALTER TABLE original_write_gate ADD COLUMN active_store text;
ALTER TABLE original_move_locations ADD COLUMN created_pg boolean NOT NULL DEFAULT false;

-- A live command cannot change identities in order to reuse receipts.
CREATE FUNCTION preserve_move_identity() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM original_switches WHERE move_id=OLD.move_id) THEN
        RAISE EXCEPTION 'live move identity is immutable';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER preserve_move_identity BEFORE UPDATE OF marker,source_identity,target_identity
    ON original_moves FOR EACH ROW EXECUTE FUNCTION preserve_move_identity();

-- Order joins against arming the gate and re-opening it after a switch.
-- An external operator fence is still required for older binaries that
-- can keep serving after their heartbeat fails.
CREATE FUNCTION check_original_switch_peer() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE selected text; tracking uuid; paused uuid;
BEGIN
    SELECT active_store,tracking_id,pause_id INTO selected,tracking,paused
      FROM original_write_gate WHERE singleton FOR SHARE;
    IF tracking IS NULL AND selected IS NULL THEN RETURN NEW; END IF;
    IF NOT ('original-tracking-v1'=ANY(NEW.capabilities))
       OR NOT ('original-switch-v1'=ANY(NEW.capabilities)) THEN
        RAISE EXCEPTION 'upgrade this Server before moving originals';
    END IF;
    IF ('original-store-' || selected)=ANY(NEW.capabilities) THEN RETURN NEW; END IF;
    IF paused=tracking AND EXISTS (
        SELECT FROM original_switches s JOIN original_moves m USING(move_id)
        WHERE s.move_id=tracking AND s.phase IN ('prepared','forward','rollback')
        AND ('original-store-' || CASE WHEN s.target_backend='pg' THEN 'pg' ELSE m.target_identity END)=ANY(NEW.capabilities)
    ) THEN RETURN NEW; END IF;
    RAISE EXCEPTION 'wrong original store for this catalog';
END;
$$;
CREATE TRIGGER original_switch_peer BEFORE INSERT OR UPDATE OF capabilities
    ON server_replica_heartbeats FOR EACH ROW EXECUTE FUNCTION check_original_switch_peer();

-- A refused manual DELETE is visible until ordinary purge succeeds.
-- A refused authorized DELETE can release only an inactive copy of
-- this artifact after a fresh check of its identity and hold. The live
-- copy still requires an authorized retry or ordinary expiry cleanup.
CREATE TABLE original_delete_retries (
    tenant_id text NOT NULL,
    evidence_id text NOT NULL,
    refused_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,evidence_id),
    FOREIGN KEY (tenant_id,evidence_id) REFERENCES evidence_artifacts
);
CREATE FUNCTION clear_original_delete_retry() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM original_delete_retries
     WHERE tenant_id=NEW.tenant_id AND evidence_id=NEW.evidence_id;
    RETURN NULL;
END;
$$;
CREATE TRIGGER clear_original_delete_retry AFTER UPDATE OF purged_at ON evidence_artifacts
    FOR EACH ROW WHEN (NEW.purged_at IS NOT NULL)
    EXECUTE FUNCTION clear_original_delete_retry();
