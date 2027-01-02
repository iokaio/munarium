-- SPDX-License-Identifier: Apache-2.0
-- Convert existing history in place. A default child would require an
-- exclusive lock and a validation scan on every attach, blocking readers.
-- Keep completed and future ranges explicit instead.
CREATE TABLE interaction_ranges (
    relation_name name PRIMARY KEY,
    lower_at timestamptz NOT NULL,
    upper_at timestamptz NOT NULL UNIQUE,
    CHECK (lower_at < upper_at)
);

CREATE TABLE interaction_holds (
    tenant_id text NOT NULL,
    id text NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (tenant_id,id,created_at)
);
CREATE INDEX ON interaction_holds (created_at);
CREATE INDEX ON interaction_admissions (created_at);

-- Keep the old data and its stronger primary key in place. The parent
-- key includes created_at. Fail quickly if a reader blocks the upgrade.
SET LOCAL lock_timeout='2s';
ALTER TABLE interactions RENAME TO interactions_prior;
-- Reuse the operator's concurrent build. Never promote an unrelated
-- index just because its name matches. An interrupted concurrent build
-- can leave an invalid index, which must be rebuilt.
DO $$
DECLARE
    prepared oid := to_regclass('interactions_range_key');
    ready boolean;
BEGIN
    IF prepared IS NOT NULL THEN
        SELECT indisvalid AND indisready INTO ready
        FROM pg_index WHERE indexrelid=prepared
          AND indrelid='interactions_prior'::regclass AND indisunique
          AND indpred IS NULL AND indnatts=3 AND indnkeyatts=3
          AND pg_get_indexdef(prepared,1,false)='tenant_id'
          AND pg_get_indexdef(prepared,2,false)='id'
          AND pg_get_indexdef(prepared,3,false)='created_at';
        IF NOT FOUND THEN
            RAISE EXCEPTION 'unexpected definition of interactions_range_key';
        END IF;
        IF NOT ready THEN
            DROP INDEX interactions_range_key;
        END IF;
    END IF;
END $$;
CREATE UNIQUE INDEX IF NOT EXISTS interactions_range_key ON interactions_prior (tenant_id,id,created_at);
ALTER TABLE interactions_prior ADD UNIQUE USING INDEX interactions_range_key;
DROP TRIGGER audit_export_interactions ON interactions_prior;
DROP TRIGGER audit_export_delete_interactions ON interactions_prior;

CREATE TABLE interactions (
    LIKE interactions_prior INCLUDING DEFAULTS INCLUDING STORAGE,
    UNIQUE (tenant_id, id, created_at)
) PARTITION BY RANGE (created_at);
CREATE INDEX ON interactions (tenant_id, uid, created_at);
CREATE INDEX ON interactions (tenant_id, session_id, created_at);
CREATE INDEX ON interactions (tenant_id, runbook_ref, created_at);
CREATE INDEX ON interactions (tenant_id, created_at DESC);

DO $attach$
DECLARE
    edge timestamptz;
    expression text;
    validated boolean;
BEGIN
    -- Only reuse a validated comparison with a finite constant. In
    -- particular, never scan max(created_at) on the prepared path.
    SELECT pg_get_expr(conbin,conrelid), convalidated
      INTO expression, validated FROM pg_constraint
      WHERE conrelid='interactions_prior'::regclass AND conname='prior_end'
        AND contype='c' AND NOT connoinherit;
    IF FOUND THEN
        edge := substring(expression FROM
            $re$^\(created_at < '([^']+)'::timestamp with time zone\)$$re$)::timestamptz;
        IF edge IS NULL OR NOT isfinite(edge) THEN
            RAISE EXCEPTION 'unexpected definition of prior_end';
        END IF;
        IF NOT validated THEN
            BEGIN
                ALTER TABLE interactions_prior VALIDATE CONSTRAINT prior_end;
            EXCEPTION WHEN check_violation THEN
                RAISE EXCEPTION 'prior_end excludes existing interactions'
                    USING HINT = 'Replace prior_end on interactions with a later cutoff covering all rows, validate it and retry the upgrade.';
            END;
        END IF;
    END IF;
    IF edge IS NULL THEN
        SELECT greatest(clock_timestamp(), max(created_at) + interval '1 microsecond')
            INTO edge FROM interactions_prior;
        EXECUTE format('ALTER TABLE interactions_prior ADD CONSTRAINT prior_end
            CHECK (created_at < %L::timestamptz) NOT VALID',edge);
        ALTER TABLE interactions_prior VALIDATE CONSTRAINT prior_end;
    END IF;
    EXECUTE format('ALTER TABLE interactions ATTACH PARTITION interactions_prior
        FOR VALUES FROM (MINVALUE) TO (%L)',edge);
    INSERT INTO interaction_ranges VALUES ('interactions_prior','-infinity',edge);
END $attach$;

-- Replace the old relation binding without changing the public columns.
CREATE OR REPLACE VIEW audit_interactions AS
SELECT tenant_id,id,uid,session_id,request_id,plane,method,runbook_ref,
       token_jti,status,latency_ms,request,response,created_at
FROM interactions
UNION ALL
SELECT tenant_id,id,uid,NULL,request_id,plane,method,NULL,
       NULL,NULL,NULL,NULL,NULL,created_at
FROM interaction_admissions;

CREATE TRIGGER audit_export_interactions AFTER INSERT ON interactions
    REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION audit_export_capture();

-- TG_TABLE_NAME on a row trigger is the child, while the export source
-- remains the parent. A range drop clears matching metadata separately.
CREATE FUNCTION audit_export_delete_interaction() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    UPDATE audit_export_events SET metadata=NULL,row_key=NULL
        WHERE source='interactions' AND tenant_id=OLD.tenant_id AND row_key=OLD.id;
    RETURN OLD;
END $$;
CREATE TRIGGER audit_export_delete_interactions AFTER DELETE ON interactions
    FOR EACH ROW EXECUTE FUNCTION audit_export_delete_interaction();

-- All replicas serialize catalog changes for a range. Only a new empty
-- table needs an exclusive lock. A blocked change rolls back promptly.
CREATE FUNCTION prepare_interaction_ranges(at_time timestamptz, ahead boolean)
RETURNS timestamptz LANGUAGE plpgsql SET search_path FROM CURRENT
SET lock_timeout='2s' SET timezone='UTC' AS $$
DECLARE
    lo timestamptz;
    hi timestamptz;
    cutoff timestamptz := at_time + CASE WHEN ahead THEN interval '7 days' ELSE interval '0' END;
    step interval := interval '1 day';
    child name;
    prev interaction_ranges%ROWTYPE;
    size_bytes bigint;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('munarium:interaction-ranges'));
    SELECT * INTO prev FROM interaction_ranges r
        WHERE isfinite(lower_at) AND upper_at <= at_time
          AND to_regclass(r.relation_name::text) IS NOT NULL
        ORDER BY upper_at DESC LIMIT 1;
    IF FOUND THEN
        size_bytes := pg_total_relation_size(prev.relation_name::regclass);
        -- Aim at about 8 GiB per range, with one to 24 hours between
        -- boundaries. A quiet interval can double the previous width.
        step := greatest(interval '1 hour',least(interval '1 day',
            (prev.upper_at-prev.lower_at) *
            least(2.0,8589934592.0/greatest(1,size_bytes))::double precision));
    END IF;
    lo := at_time;
    LOOP
        SELECT r.upper_at INTO hi FROM interaction_ranges r
            JOIN pg_inherits i ON i.inhparent='interactions'::regclass
              AND i.inhrelid=to_regclass(r.relation_name::text)
            WHERE r.lower_at<=lo AND r.upper_at>lo;
        IF NOT FOUND THEN
            -- Skip empty time while a deployment was stopped. Never
            -- manufacture a replacement for a table that has detached
            -- with data still in it.
            DELETE FROM interaction_ranges r
                WHERE r.lower_at<=lo AND r.upper_at>lo
                  AND to_regclass(r.relation_name::text) IS NULL;
            IF EXISTS(SELECT FROM interaction_ranges r WHERE r.lower_at<=lo AND r.upper_at>lo) THEN
                RAISE EXCEPTION 'audit range detached with data, operator repair required';
            END IF;
            SELECT coalesce(max(upper_at),lo) INTO lo FROM interaction_ranges WHERE upper_at<=lo;
            IF at_time-lo > step THEN lo:=at_time; END IF;
            SELECT least(lo+step,min(lower_at)) INTO hi FROM interaction_ranges WHERE lower_at>lo;
            child := ('interactions_r_' || (extract(epoch FROM lo)*1000000)::bigint)::name;
            EXECUTE format('CREATE TABLE %I (LIKE interactions INCLUDING DEFAULTS INCLUDING STORAGE)',child);
            EXECUTE format('ALTER TABLE %I ADD CHECK (created_at >= %L AND created_at < %L)',child,lo,hi);
            EXECUTE format('ALTER TABLE interactions ATTACH PARTITION %I FOR VALUES FROM (%L) TO (%L)',child,lo,hi);
            INSERT INTO interaction_ranges VALUES (child,lo,hi);
        END IF;
        lo:=hi;
        EXIT WHEN lo>cutoff;
    END LOOP;
    RETURN lo;
END $$;

SELECT prepare_interaction_ranges(clock_timestamp(),true);

-- A short admission must also have somewhere to put its result before the
-- effect. Check once per statement, not once per admitted row.
CREATE FUNCTION check_interaction_destination() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF EXISTS(
        SELECT FROM opening a WHERE NOT EXISTS (
            SELECT FROM interaction_ranges r JOIN pg_inherits i
              ON i.inhparent='interactions'::regclass AND i.inhrelid=to_regclass(r.relation_name::text)
            WHERE a.created_at>=r.lower_at AND a.created_at<r.upper_at
        )
    ) THEN
        RAISE EXCEPTION USING ERRCODE='23514', MESSAGE='missing audit range',
            TABLE='interactions';
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER check_interaction_destination AFTER INSERT ON interaction_admissions
    REFERENCING NEW TABLE AS opening FOR EACH STATEMENT EXECUTE FUNCTION check_interaction_destination();

-- One durable work item per detached range. The primary key also bounds
-- the export reader's lookup. No new per-event index is needed.
CREATE TABLE interaction_retirements (
    upper_at timestamptz PRIMARY KEY,
    lower_at timestamptz NOT NULL,
    relation_name name NOT NULL UNIQUE,
    last_tenant text,
    last_id text,
    last_at timestamptz,
    cleared boolean NOT NULL DEFAULT false
);

CREATE FUNCTION check_interaction_hold() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF NOT EXISTS (
        SELECT FROM interaction_ranges r JOIN pg_inherits i
          ON i.inhparent='interactions'::regclass AND i.inhrelid=to_regclass(r.relation_name::text)
        WHERE r.lower_at<=NEW.created_at AND r.upper_at>NEW.created_at
    ) THEN
        RAISE EXCEPTION 'cannot hold an interaction outside an attached audit range';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER check_interaction_hold BEFORE INSERT OR UPDATE ON interaction_holds
    FOR EACH ROW EXECUTE FUNCTION check_interaction_hold();

-- No row means idle. A null row means one page was processed. Return the
-- locked child's name only on a later call, after the last page committed.
-- The caller must finish that work item in this same transaction.
-- No lock on the live parent survives the detach transaction.
CREATE FUNCTION finish_interaction_retirement() RETURNS SETOF name
LANGUAGE plpgsql SET search_path FROM CURRENT SET lock_timeout='100ms' AS $$
DECLARE
    item interaction_retirements%ROWTYPE;
    tail record;
BEGIN
    SELECT * INTO item FROM interaction_retirements ORDER BY upper_at LIMIT 1 FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    IF item.cleared THEN
        RETURN NEXT item.relation_name;
        RETURN;
    END IF;
    -- Use the child primary key and audit_export_by_origin. No offset,
    -- no full export history scan. Commit the cursor with each batch.
    EXECUTE format('WITH page AS MATERIALIZED (
            SELECT tenant_id,id,created_at FROM %I
            WHERE $1::text IS NULL OR (tenant_id,id,created_at)>($1,$2,$3)
            ORDER BY tenant_id,id,created_at LIMIT 512
        ), cleanup AS (
            UPDATE audit_export_events e SET metadata=NULL,row_key=NULL
            FROM page p WHERE e.source=''interactions'' AND e.row_key IS NOT NULL
              AND e.tenant_id=p.tenant_id AND e.row_key=p.id AND e.recorded_at=p.created_at
        )
        SELECT tenant_id,id,created_at FROM page
        ORDER BY tenant_id DESC,id DESC,created_at DESC LIMIT 1',item.relation_name)
        INTO tail USING item.last_tenant,item.last_id,item.last_at;
    UPDATE interaction_retirements SET last_tenant=tail.tenant_id,last_id=tail.id,
        last_at=tail.created_at,cleared=tail.tenant_id IS NULL WHERE upper_at=item.upper_at;
    RETURN NEXT NULL::name;
END $$;

CREATE FUNCTION retire_interaction_ranges(cutoff timestamptz)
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
        -- Serialize with export page preparation, never network delivery.
        -- Let queued inserts finish. A lock timeout rolls back this pass.
        PERFORM pg_advisory_xact_lock('audit_export_events'::regclass::int,119);
        LOCK TABLE ONLY interactions IN ACCESS EXCLUSIVE MODE;
        LOCK TABLE interaction_holds,interaction_admissions IN SHARE MODE;
        IF EXISTS(SELECT FROM interaction_holds WHERE created_at>=item.lower_at AND created_at<item.upper_at)
            OR EXISTS(SELECT FROM interaction_admissions WHERE created_at>=item.lower_at AND created_at<item.upper_at)
        THEN RETURN 0; END IF;
        EXECUTE format('ALTER TABLE interactions DETACH PARTITION %I',item.relation_name);
        INSERT INTO interaction_retirements (relation_name,lower_at,upper_at)
            VALUES (item.relation_name,item.lower_at,item.upper_at);
        DELETE FROM interaction_ranges WHERE relation_name=item.relation_name;
        removed := removed + 1;
        EXIT;
    END LOOP;
    RETURN removed;
END $$;
