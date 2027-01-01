-- SPDX-License-Identifier: Apache-2.0
-- Install once on the disposable joined database after migrations, before
-- the synthetic call. Observe transient values without saving the tuples.
CREATE TABLE trial_seen (
    run_id text,
    phase text,
    matches integer NOT NULL
);
CREATE FUNCTION trial_observe() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    item jsonb := to_jsonb(NEW);
    hits integer;
BEGIN
    SELECT count(*) INTO hits FROM jsonb_each_text(item) f
    WHERE encode(sha256(convert_to(f.value,'UTF8')),'hex') = TG_ARGV[0]
       OR CASE WHEN f.value ~ '^\\x[0-9a-f]+$' AND length(f.value)%2=0
            THEN encode(sha256(decode(substr(f.value,3),'hex')),'hex') = TG_ARGV[0]
            ELSE false END;
    IF TG_TABLE_NAME='cq_run' OR hits>0 THEN
        INSERT INTO trial_seen VALUES(item->>'invocation_id',item->>'state',hits);
    END IF;
    RETURN NULL;
END;
$$;

-- Calibrate with a non-program marker in a temporary relation. Exercise
-- both representations, then discard these counts before observing runs.
DO $$
DECLARE
    marker text := 'observer calibration';
BEGIN
    CREATE TEMP TABLE trial_probe (sample text, raw bytea) ON COMMIT DROP;
    EXECUTE format('CREATE TRIGGER trial_capture AFTER INSERT ON trial_probe
        FOR EACH ROW EXECUTE FUNCTION trial_observe(%L)',
        encode(sha256(convert_to(marker,'UTF8')),'hex'));
    INSERT INTO trial_probe VALUES (marker,NULL),(NULL,convert_to(marker,'UTF8'));
    IF (SELECT count(*) FROM trial_seen WHERE matches=1)<>2 THEN
        RAISE EXCEPTION 'observer calibration failed';
    END IF;
    DELETE FROM trial_seen;
END;
$$;

DO $$
DECLARE
    rel regclass;
    expected text := '4a747dba2215a135b4058f12acaf6c51fbe11980e508ef0b599b13878d84a3b4';
BEGIN
    FOR rel IN SELECT oid::regclass FROM pg_class
      WHERE relnamespace=current_schema()::regnamespace AND relkind='r' AND left(relname,3)='cq_'
    LOOP
        EXECUTE format('CREATE TRIGGER trial_capture AFTER INSERT OR UPDATE ON %s
            FOR EACH ROW EXECUTE FUNCTION trial_observe(%L)',rel,expected);
    END LOOP;
END;
$$;
