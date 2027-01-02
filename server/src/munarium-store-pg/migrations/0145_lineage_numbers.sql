-- SPDX-License-Identifier: Apache-2.0
-- A new number in a lineage must be above every number that any of its versions
-- gave. current_seq holds the highest number of a claim. other_seq holds the
-- highest number of an anchor, a promise or a counter. It is a column of its
-- own because certified answers record current_seq to detect new claims.
-- The triggers also serve an older Server that still runs beside a new one.
--
-- This statement waits for the ledger writes that are running and holds new
-- ones until the commit. Each of them locks lineage_heads before other tables.
--
-- `munarium-server migrate --prepare` can have made the column and the
-- triggers before. When it has also filled the column, its comment says so.
ALTER TABLE lineage_heads ADD COLUMN IF NOT EXISTS other_seq BIGINT NOT NULL DEFAULT 0;

CREATE OR REPLACE FUNCTION raise_other_seq() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE given bigint := NEW.seq;
BEGIN
    IF TG_TABLE_NAME = 'promises' THEN
        given := greatest(given, NEW.fulfilled_seq);
    END IF;
    UPDATE lineage_heads h SET other_seq = given
      FROM memory_versions v
     WHERE v.tenant_id = NEW.tenant_id AND v.id = NEW.version_id
       AND h.tenant_id = v.tenant_id AND h.lineage_root_id = v.lineage_root_id
       AND h.other_seq < given;
    RETURN NULL;
END;
$$;
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_trigger
                    WHERE tgrelid = 'anchors'::regclass AND tgname = 'raise_other_seq') THEN
        CREATE TRIGGER raise_other_seq AFTER INSERT OR UPDATE OF seq ON anchors
            FOR EACH ROW EXECUTE FUNCTION raise_other_seq();
        CREATE TRIGGER raise_other_seq AFTER INSERT OR UPDATE OF seq, fulfilled_seq ON promises
            FOR EACH ROW EXECUTE FUNCTION raise_other_seq();
        CREATE TRIGGER raise_other_seq AFTER INSERT OR UPDATE OF seq ON mesh_counters
            FOR EACH ROW EXECUTE FUNCTION raise_other_seq();
    END IF;
END $$;

DO $$
BEGIN
    IF EXISTS (SELECT FROM pg_attribute
                WHERE attrelid = 'lineage_heads'::regclass AND attname = 'other_seq'
                  AND col_description(attrelid, attnum) = 'prepared') THEN
        COMMENT ON COLUMN lineage_heads.other_seq IS NULL;
        RETURN;
    END IF;
    UPDATE lineage_heads h SET other_seq = used.seq
      FROM (SELECT v.tenant_id, v.lineage_root_id, max(n.seq) AS seq
              FROM (SELECT tenant_id, version_id, max(seq) AS seq FROM anchors GROUP BY 1, 2
                    UNION ALL
                    SELECT tenant_id, version_id, max(greatest(seq, fulfilled_seq)) FROM promises GROUP BY 1, 2
                    UNION ALL
                    SELECT tenant_id, version_id, max(seq) FROM mesh_counters GROUP BY 1, 2) n
              JOIN memory_versions v ON v.tenant_id = n.tenant_id AND v.id = n.version_id
             GROUP BY 1, 2) used
     WHERE h.tenant_id = used.tenant_id AND h.lineage_root_id = used.lineage_root_id
       AND h.other_seq < used.seq;
END $$;
