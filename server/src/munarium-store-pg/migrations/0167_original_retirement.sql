-- SPDX-License-Identifier: Apache-2.0
-- A retirement closes only the inactive location. An active one has a
-- distinct hand-back to ordinary cleanup, never a deletion receipt.
ALTER TABLE original_switches ADD COLUMN release_observed_at timestamptz;
ALTER TABLE original_move_locations ADD COLUMN ordinary_cleanup_at timestamptz;
ALTER TABLE original_move_locations ADD COLUMN declared_by text;
ALTER TABLE original_move_locations ADD COLUMN retirement_proof text;
CREATE FUNCTION original_retirement_outcome() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.retired_at IS NOT NULL AND NEW.ordinary_cleanup_at IS NOT NULL THEN
        RAISE EXCEPTION 'a live original cannot be retired';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER original_retirement_outcome BEFORE INSERT OR UPDATE ON original_move_locations
    FOR EACH ROW EXECUTE FUNCTION original_retirement_outcome();
CREATE INDEX original_location_pending ON original_move_locations
    (move_id, location, tenant_id, kind, object_id)
    WHERE retired_at IS NULL AND ordinary_cleanup_at IS NULL;

CREATE OR REPLACE FUNCTION original_move_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM original_move_locations
               WHERE tenant_id=NEW.tenant_id AND kind=TG_ARGV[0]
                 AND object_id=(to_jsonb(NEW)->>TG_ARGV[1]) AND retired_at IS NULL
                 AND ordinary_cleanup_at IS NULL) THEN
        RAISE EXCEPTION 'original move cleanup pending' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END;
$$;
