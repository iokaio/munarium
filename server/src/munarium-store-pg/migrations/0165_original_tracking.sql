-- SPDX-License-Identifier: Apache-2.0
-- No tracking until the operator arms a specific move under the gate lock.
-- Writers admitted before that change must drain before the first copy.
ALTER TABLE original_write_gate ADD COLUMN tracking_id uuid REFERENCES original_moves;
ALTER TABLE original_writers ADD COLUMN tracking_id uuid REFERENCES original_moves;
ALTER TABLE original_move_locations ADD COLUMN attempt_id uuid;

-- This row outlives the byte operation even when its request is cancelled.
-- Expiring the writer removes it and invalidates a concurrent copy again.
CREATE TABLE original_writer_paths (
    writer_id uuid NOT NULL REFERENCES original_writers ON DELETE CASCADE,
    move_id uuid NOT NULL REFERENCES original_moves,
    tenant_id text NOT NULL,
    path text NOT NULL,
    PRIMARY KEY (writer_id,tenant_id,path)
);
CREATE INDEX original_paths_by_move ON original_writer_paths(move_id,tenant_id,path);

CREATE FUNCTION original_path_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE item original_writer_paths;
BEGIN
    IF TG_OP='DELETE' THEN item := OLD; ELSE item := NEW; END IF;
    UPDATE original_move_locations SET attempt_id=NULL, verified_pass=NULL
     WHERE move_id=item.move_id AND tenant_id=item.tenant_id AND path=item.path
       AND location IN ('source','target') AND retired_at IS NULL AND (attempt_id IS NOT NULL OR verified_pass IS NOT NULL);
    RETURN NULL;
END;
$$;
CREATE TRIGGER original_path_changed AFTER INSERT OR DELETE ON original_writer_paths
    FOR EACH ROW EXECUTE FUNCTION original_path_changed();

-- Direct PostgreSQL blob changes (including cleanup) commit with their
-- invalidation. The store prefixes blob names with the tenant and a slash.
CREATE FUNCTION original_blob_changed() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE owner_id text; name text; tracking uuid;
BEGIN
    SELECT tracking_id INTO tracking FROM original_write_gate WHERE singleton;
    IF tracking IS NULL OR NOT EXISTS (
        SELECT FROM original_moves WHERE move_id=tracking AND source_identity='pg'
    ) THEN RETURN NULL; END IF;
    IF TG_OP='DELETE' THEN
        owner_id := OLD.tenant_id;
        name := OLD.blob_name;
    ELSE
        owner_id := NEW.tenant_id;
        name := NEW.blob_name;
    END IF;
    UPDATE original_move_locations SET attempt_id=NULL, verified_pass=NULL
     WHERE move_id=tracking AND tenant_id=owner_id AND path=substr(name,length(owner_id)+2)
       AND location IN ('source','target') AND retired_at IS NULL AND (attempt_id IS NOT NULL OR verified_pass IS NOT NULL);
    RETURN NULL;
END;
$$;
CREATE TRIGGER original_blob_changed AFTER INSERT OR UPDATE OR DELETE ON source_blobs
    FOR EACH ROW EXECUTE FUNCTION original_blob_changed();
