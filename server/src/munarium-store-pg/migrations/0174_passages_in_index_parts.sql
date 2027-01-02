-- SPDX-License-Identifier: Apache-2.0
-- The passages of a collection version can be only in the parts of its index in
-- the object store. Such a version has a row here and no passages in
-- collection_chunks. Without a row a version has its passages there, as before.
-- A retired version keeps its row, so that no reader looks for passages.
CREATE TABLE index_passage_places (
    tenant_id TEXT NOT NULL,
    index_version_id TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, index_version_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE
);

-- The number of passages of each document and a digest over all that a passage
-- consists of. Null until somebody counted them. Every version in parts has both.
ALTER TABLE index_filter_sources
    ADD COLUMN passages BIGINT,
    ADD COLUMN passages_sha256 BYTEA;

-- Every present row is null, so the check need not read the table.
DO $$
BEGIN
    ALTER TABLE index_filter_sources ADD CONSTRAINT index_filter_sources_counted CHECK (
        (passages IS NULL) = (passages_sha256 IS NULL) AND (passages IS NULL OR passages >= 0)
    ) NOT VALID;
END $$;

-- A version in parts reads from no base, and nobody reads from it as a base.
-- Both changes lock the version first, so two of them cannot pass each other.
CREATE FUNCTION refuse_base_in_parts() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    without_rows TEXT;
BEGIN
    PERFORM FROM index_versions v
      WHERE v.tenant_id = NEW.tenant_id
        AND v.id IN (NEW.index_version_id, NEW.base_index_version_id)
      ORDER BY v.id FOR KEY SHARE;
    SELECT min(p.index_version_id) INTO without_rows FROM index_passage_places p
     WHERE p.tenant_id = NEW.tenant_id
       AND p.index_version_id IN (NEW.index_version_id, NEW.base_index_version_id);
    IF without_rows IS NOT NULL THEN
        RAISE EXCEPTION 'the passages of index version % are only in the parts of its index',
            without_rows USING ERRCODE = 'object_not_in_prerequisite_state';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER base_not_in_parts BEFORE INSERT OR UPDATE ON index_version_bases
    FOR EACH ROW EXECUTE FUNCTION refuse_base_in_parts();

CREATE FUNCTION refuse_parts_of_base() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM FROM index_versions v
      WHERE v.tenant_id = NEW.tenant_id AND v.id = NEW.index_version_id FOR UPDATE;
    IF EXISTS (SELECT FROM index_version_bases b
                WHERE b.tenant_id = NEW.tenant_id
                  AND NEW.index_version_id IN (b.index_version_id, b.base_index_version_id)) THEN
        RAISE EXCEPTION 'index version % shares passages with another version', NEW.index_version_id
            USING ERRCODE = 'object_in_use';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER parts_not_of_base BEFORE INSERT OR UPDATE ON index_passage_places
    FOR EACH ROW EXECUTE FUNCTION refuse_parts_of_base();
