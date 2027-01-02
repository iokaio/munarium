-- SPDX-License-Identifier: Apache-2.0
-- Range placement is independent of the lifetime of the detached child.
-- Only an actual retirement releases a prefix. Repair of a missing table
-- alone never permits collection.
ALTER TABLE interactions ADD COLUMN body_links jsonb;
CREATE OR REPLACE VIEW audit_interactions AS
SELECT tenant_id,id,uid,session_id,request_id,plane,method,runbook_ref,
       token_jti,status,latency_ms,request,response,created_at,body_links
FROM interactions
UNION ALL
SELECT tenant_id,id,uid,NULL,request_id,plane,method,NULL,
       NULL,NULL,NULL,NULL,NULL,created_at,NULL
FROM interaction_admissions;

CREATE TABLE interaction_body_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    destination text NOT NULL,
    installation uuid NOT NULL DEFAULT gen_random_uuid(),
    external boolean NOT NULL DEFAULT false,
    counter bigint NOT NULL DEFAULT 0 CHECK (counter>=0),
    provisioned boolean NOT NULL DEFAULT false,
    stopped boolean NOT NULL DEFAULT false
);

CREATE TABLE interaction_body_ranges (
    prefix uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    relation_name name NOT NULL,
    lower_at timestamptz NOT NULL,
    upper_at timestamptz NOT NULL,
    detached boolean NOT NULL DEFAULT false,
    observed_at timestamptz,
    eligible_at timestamptz,
    recheck_at timestamptz,
    removed bigint NOT NULL DEFAULT 0,
    finished_at timestamptz
);
CREATE UNIQUE INDEX interaction_body_live ON interaction_body_ranges (upper_at) WHERE NOT detached;
CREATE INDEX interaction_body_pending ON interaction_body_ranges (eligible_at)
    WHERE detached AND finished_at IS NULL;

CREATE TABLE interaction_statistics (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    requested bigint NOT NULL DEFAULT 1,
    completed bigint NOT NULL DEFAULT 0
);
INSERT INTO interaction_statistics DEFAULT VALUES;

CREATE FUNCTION interaction_range_added() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    UPDATE interaction_statistics SET requested=requested+1;
    -- Keep an existing placement through repair of the same interval.
    IF EXISTS (SELECT FROM interaction_body_ranges WHERE NOT detached
        AND lower_at=NEW.lower_at AND upper_at=NEW.upper_at) THEN RETURN NEW; END IF;
    IF (SELECT external FROM interaction_body_policy) THEN
        INSERT INTO interaction_body_ranges (relation_name,lower_at,upper_at)
        VALUES (NEW.relation_name,NEW.lower_at,NEW.upper_at);
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER interaction_range_added AFTER INSERT ON interaction_ranges
    FOR EACH ROW EXECUTE FUNCTION interaction_range_added();

CREATE FUNCTION interaction_range_retired() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    UPDATE interaction_body_ranges SET detached=true
    WHERE NOT detached AND upper_at=NEW.upper_at AND lower_at=NEW.lower_at AND relation_name=NEW.relation_name;
    RETURN NEW;
END $$;
CREATE TRIGGER interaction_range_retired AFTER INSERT ON interaction_retirements
    FOR EACH ROW EXECUTE FUNCTION interaction_range_retired();

-- Roll out readers first. Never reassign a prefix. On rollback, already
-- assigned prefixes keep their policy through retirement.
CREATE FUNCTION interaction_body_placement(use_objects boolean) RETURNS void
LANGUAGE plpgsql SET search_path FROM CURRENT SET lock_timeout='100ms' AS $$
DECLARE
    r interaction_ranges%ROWTYPE;
    occupied boolean;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('munarium:interaction-ranges'));
    UPDATE interaction_body_policy SET external=use_objects WHERE provisioned;
    IF NOT FOUND THEN RAISE EXCEPTION 'provision the audit destination first'; END IF;
    IF NOT use_objects THEN RETURN; END IF;
    LOCK TABLE ONLY interactions IN SHARE MODE;
    LOCK TABLE interaction_admissions IN SHARE MODE;
    FOR r IN SELECT * FROM interaction_ranges WHERE lower_at>clock_timestamp() ORDER BY upper_at LOOP
        IF EXISTS (SELECT FROM interaction_body_ranges b WHERE NOT b.detached AND b.upper_at=r.upper_at)
            OR EXISTS (SELECT FROM interaction_admissions WHERE created_at>=r.lower_at AND created_at<r.upper_at)
        THEN CONTINUE; END IF;
        EXECUTE format('SELECT EXISTS (SELECT FROM %I)',r.relation_name) INTO occupied;
        IF NOT occupied AND r.lower_at>clock_timestamp() THEN
            INSERT INTO interaction_body_ranges (relation_name,lower_at,upper_at)
            VALUES (r.relation_name,r.lower_at,r.upper_at);
        END IF;
    END LOOP;
END $$;

-- The only publication point. A stale writer cannot refer to an object
-- in a detached prefix, even if the same dates are later prepared again.
CREATE FUNCTION check_interaction_body_range() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM interaction_body_policy) AND
       NOT EXISTS (SELECT FROM recorded WHERE body_links IS NOT NULL) THEN RETURN NULL; END IF;
    IF EXISTS (
        SELECT FROM recorded e LEFT JOIN LATERAL (
            SELECT prefix,lower_at FROM interaction_body_ranges b
            WHERE NOT detached AND b.upper_at>e.created_at ORDER BY upper_at LIMIT 1
        ) p ON p.lower_at<=e.created_at
        WHERE p.prefix::text IS DISTINCT FROM (e.body_links->>'range')
           OR (e.body_links IS NOT NULL AND (p.prefix IS NULL
             OR e.id IS DISTINCT FROM (e.body_links->>'id')))
    ) THEN
        RAISE EXCEPTION 'audit body placement changed' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER check_interaction_body_range AFTER INSERT ON interactions
    REFERENCING NEW TABLE AS recorded FOR EACH STATEMENT EXECUTE FUNCTION check_interaction_body_range();
