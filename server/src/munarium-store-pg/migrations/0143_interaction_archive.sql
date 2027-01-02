-- SPDX-License-Identifier: Apache-2.0
-- Register the archive before any replica can retire history. A replica
-- without access to the configured store cannot bypass the database gate.
CREATE TABLE interaction_archive_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    destination text NOT NULL
);
CREATE TABLE interaction_archives (
    relation_name name PRIMARY KEY,
    ticket uuid NOT NULL,
    lease_until timestamptz NOT NULL,
    manifest text,
    verified_at timestamptz,
    retired_at timestamptz
);
CREATE FUNCTION interaction_archive_changed() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    DELETE FROM interaction_archives WHERE relation_name=TG_TABLE_NAME AND retired_at IS NULL;
    RETURN NULL;
END $$;

CREATE FUNCTION claim_interaction_archive(cutoff timestamptz, owner_id uuid)
RETURNS text LANGUAGE plpgsql SET search_path FROM CURRENT SET lock_timeout='1s' AS $$
DECLARE
    item interaction_ranges%ROWTYPE;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('munarium:interaction-ranges'));
    SELECT r.* INTO item FROM interaction_ranges r
      WHERE r.upper_at<=cutoff
        AND EXISTS (SELECT FROM pg_inherits WHERE inhparent='interactions'::regclass
            AND inhrelid=to_regclass(r.relation_name::text))
        AND NOT EXISTS(SELECT FROM interaction_holds WHERE created_at>=r.lower_at AND created_at<r.upper_at)
        AND NOT EXISTS(SELECT FROM interaction_admissions WHERE created_at>=r.lower_at AND created_at<r.upper_at)
        AND NOT EXISTS(SELECT FROM interaction_archives a WHERE a.relation_name=r.relation_name
            AND (a.verified_at IS NOT NULL OR a.lease_until>clock_timestamp()))
      ORDER BY upper_at LIMIT 1;
    IF NOT FOUND THEN RETURN NULL; END IF;
    -- A late completion invalidates the whole attempt. No database
    -- transaction is held while the object store is being contacted.
    EXECUTE format('CREATE OR REPLACE TRIGGER invalidate_archive
       AFTER INSERT OR UPDATE OR DELETE ON %I FOR EACH ROW
       EXECUTE FUNCTION interaction_archive_changed()',item.relation_name);
    INSERT INTO interaction_archives (relation_name,ticket,lease_until)
       VALUES (item.relation_name,owner_id,clock_timestamp()+interval '5 minutes')
       ON CONFLICT (relation_name) DO UPDATE
       SET ticket=excluded.ticket,lease_until=excluded.lease_until
       WHERE interaction_archives.retired_at IS NULL;
    IF NOT FOUND THEN RAISE EXCEPTION 'audit archive name reused'; END IF;
    RETURN item.relation_name::text;
END $$;

CREATE OR REPLACE FUNCTION retire_interaction_ranges(cutoff timestamptz)
RETURNS bigint LANGUAGE plpgsql SET search_path FROM CURRENT SET lock_timeout='100ms' AS $$
DECLARE
    item interaction_ranges%ROWTYPE;
    removed bigint := 0;
BEGIN
    IF cutoff IS NULL OR cutoff >= clock_timestamp() THEN RETURN 0; END IF;
    PERFORM pg_advisory_xact_lock(hashtext('munarium:interaction-ranges'));
    -- A hold or pending admission on any tenant protects the whole range.
    -- Serialize their creation with the final check and detach.
    FOR item IN SELECT * FROM interaction_ranges WHERE upper_at<=cutoff ORDER BY upper_at LOOP
        IF EXISTS(SELECT FROM interaction_holds WHERE created_at>=item.lower_at AND created_at<item.upper_at)
            OR EXISTS(SELECT FROM interaction_admissions WHERE created_at>=item.lower_at AND created_at<item.upper_at)
        THEN CONTINUE; END IF;
        IF NOT EXISTS (SELECT FROM pg_inherits WHERE inhparent='interactions'::regclass
            AND inhrelid=to_regclass(item.relation_name::text)) THEN CONTINUE; END IF;
        IF EXISTS(SELECT FROM interaction_archive_policy)
           AND NOT EXISTS(SELECT FROM interaction_archives a WHERE a.relation_name=item.relation_name
                          AND a.verified_at IS NOT NULL AND a.retired_at IS NULL) THEN CONTINUE; END IF;
        -- Serialize with export page preparation, never network delivery.
        -- Let queued inserts finish. A lock timeout rolls back this pass.
        PERFORM pg_advisory_xact_lock('audit_export_events'::regclass::int,119);
        LOCK TABLE ONLY interactions IN ACCESS EXCLUSIVE MODE;
        LOCK TABLE interaction_holds,interaction_admissions IN SHARE MODE;
        IF EXISTS(SELECT FROM interaction_holds WHERE created_at>=item.lower_at AND created_at<item.upper_at)
            OR EXISTS(SELECT FROM interaction_admissions WHERE created_at>=item.lower_at AND created_at<item.upper_at)
        THEN RETURN 0; END IF;
        IF EXISTS(SELECT FROM interaction_archive_policy) THEN
            UPDATE interaction_archives SET retired_at=clock_timestamp()
            WHERE relation_name=item.relation_name AND verified_at IS NOT NULL
                AND manifest IS NOT NULL AND retired_at IS NULL;
            IF NOT FOUND THEN RETURN 0; END IF;
        END IF;
        EXECUTE format('ALTER TABLE interactions DETACH PARTITION %I',item.relation_name);
        INSERT INTO interaction_retirements (relation_name,lower_at,upper_at)
            VALUES (item.relation_name,item.lower_at,item.upper_at);
        DELETE FROM interaction_ranges WHERE relation_name=item.relation_name;
        removed := removed + 1;
        EXIT;
    END LOOP;
    RETURN removed;
END $$;
