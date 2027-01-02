-- SPDX-License-Identifier: Apache-2.0
-- A transaction holds one retention lock for each tenant, however many rows it
-- writes. Migration 0040 locked the path of every written row, so the build of
-- a large collection ran out of shared memory for locks.
--
-- Writers of a tenant share its lock. A denial takes it alone, so that it waits
-- for every writer that has already checked for a denial.
CREATE OR REPLACE FUNCTION enforce_source_retention() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    source_path TEXT;
    status_only BOOLEAN := false;
BEGIN
    IF TG_TABLE_NAME = 'source_blobs' THEN
        source_path := substring(NEW.blob_name FROM char_length(NEW.tenant_id) + 2);
    ELSIF TG_TABLE_NAME = 'sources' THEN
        source_path := NEW.filename;
        IF TG_OP = 'UPDATE' THEN
            -- Every column but these two brings back bytes or a source. A
            -- build always states a status. An upload of the same bytes
            -- clears it, and it must not lock the path after the tenant.
            status_only := NEW.extraction_status IS NOT NULL
                AND to_jsonb(NEW) - ARRAY['extraction_status', 'extraction_method']
                  = to_jsonb(OLD) - ARRAY['extraction_status', 'extraction_method'];
        END IF;
    ELSE
        SELECT filename INTO source_path FROM sources
            WHERE tenant_id=NEW.tenant_id AND source_id=NEW.source_id;
    END IF;
    IF source_path IS NULL OR source_path LIKE 'evidence/%' THEN
        RETURN NEW;
    END IF;
    -- A transaction writes one original, and two writers of one path must not
    -- meet. An index build of 1.6 writes only extraction states and does not
    -- check at its end, so it keeps the lock of each path until it commits.
    -- A build that does check says so, and takes no lock here: a denial would
    -- wait for the whole build, and every new writer behind the denial.
    IF TG_TABLE_NAME = 'source_blobs' OR (status_only AND
        current_setting('munarium.build_checks_retention', true) IS DISTINCT FROM 'on')
    THEN
        PERFORM pg_advisory_xact_lock(
            hashtextextended('source-retention/' || NEW.tenant_id || '/' || source_path, 0));
    END IF;
    -- An insert can turn into an update of a row that a build holds. Wait for
    -- the row first, as an update does before its triggers run: a writer that
    -- waits with the tenant's lock holds back a denial, and every other writer
    -- behind the denial.
    IF TG_TABLE_NAME = 'sources' AND TG_OP = 'INSERT' THEN
        PERFORM 1 FROM sources
            WHERE tenant_id=NEW.tenant_id AND source_id=NEW.source_id FOR NO KEY UPDATE;
    END IF;
    IF NOT status_only THEN
        PERFORM pg_advisory_xact_lock_shared(
            hashtext('munarium:source-retention'), hashtext(NEW.tenant_id));
    END IF;
    -- Each statement of this function reads what has committed by now, so this
    -- sees every denial that the lock above had to wait for.
    IF EXISTS(SELECT 1 FROM source_retention WHERE tenant_id=NEW.tenant_id AND path=source_path AND denied) THEN
        RAISE EXCEPTION 'source is denied by retention policy' USING ERRCODE='23514';
    END IF;
    RETURN NEW;
END;
$$;

-- The database takes the lock of a new denial, so that a Server of 1.6, which
-- locks only the path, is safe beside writers that no longer lock paths.
CREATE FUNCTION order_source_denial() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.denied THEN
        IF TG_OP = 'UPDATE' THEN
            IF OLD.denied THEN RETURN NEW; END IF;
        END IF;
        PERFORM pg_advisory_xact_lock(
            hashtext('munarium:source-retention'), hashtext(NEW.tenant_id));
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER source_retention_denial_order BEFORE INSERT OR UPDATE ON source_retention
    FOR EACH ROW EXECUTE FUNCTION order_source_denial();
