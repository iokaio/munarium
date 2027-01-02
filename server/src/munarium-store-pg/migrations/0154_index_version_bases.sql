-- SPDX-License-Identifier: Apache-2.0
-- A version of a collection can hold passages only for the documents that
-- differ from an older version, its base. All other passages are read from the
-- base. A base holds all of its own passages.
CREATE TABLE index_version_bases (
    tenant_id TEXT NOT NULL,
    index_version_id TEXT NOT NULL,
    base_index_version_id TEXT NOT NULL CHECK (base_index_version_id <> index_version_id),
    PRIMARY KEY (tenant_id, index_version_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, base_index_version_id)
        REFERENCES index_versions (tenant_id, id)
);
CREATE INDEX index_version_bases_base
    ON index_version_bases (tenant_id, base_index_version_id);

-- The documents whose passages in the base do not belong to the version:
-- changed, removed and new ones.
CREATE TABLE index_version_replaced (
    tenant_id TEXT NOT NULL,
    index_version_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    PRIMARY KEY (tenant_id, index_version_id, source_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_version_bases (tenant_id, index_version_id) ON DELETE CASCADE
);

-- The version whose rows a version reads beside its own, or null. Ask for it in
-- a subquery of its own. PostgreSQL runs that once for each statement, and a
-- bare call in a condition once for each passage.
CREATE FUNCTION passage_base(tenant text, version_id text) RETURNS text
LANGUAGE sql STABLE STRICT PARALLEL SAFE AS $$
    SELECT b.base_index_version_id FROM index_version_bases b
     WHERE b.tenant_id = tenant AND b.index_version_id = version_id
$$;

-- As in 0123. A certified passage of a version can be a row of its base.
CREATE OR REPLACE FUNCTION retire_certified_passages() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE certified_answers z SET contents=NULL,
           state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
     WHERE contents IS NOT NULL AND EXISTS (
        SELECT FROM changed_chunks k
         WHERE k.tenant_id=z.tenant_id AND k.collection_id=ANY(z.collections)
           AND k.source_id=ANY(z.source_ids)
           AND (z.contents->'pins'->'passages' @> jsonb_build_array(jsonb_build_object(
                   'collection_id',k.collection_id,'index_version',k.index_version_id,'chunk_id',k.chunk_id))
             OR EXISTS (
                SELECT FROM index_version_bases b
                 WHERE b.tenant_id=k.tenant_id AND b.base_index_version_id=k.index_version_id
                   AND z.contents->'pins'->'passages' @> jsonb_build_array(jsonb_build_object(
                       'collection_id',k.collection_id,'index_version',b.index_version_id,'chunk_id',k.chunk_id))
                   AND NOT EXISTS (
                       SELECT FROM index_version_replaced r
                        WHERE r.tenant_id=b.tenant_id AND r.index_version_id=b.index_version_id
                          AND r.source_id=k.source_id))));
    RETURN NULL;
END;
$$;

-- An older release does not know bases. Its clean-up of old versions must not
-- take away passages that a newer version still reads.
CREATE FUNCTION keep_base_passages() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    version text;
BEGIN
    SELECT b.index_version_id INTO version
      FROM (SELECT DISTINCT tenant_id, index_version_id FROM removed_chunks) d
      JOIN index_version_bases b
        ON b.tenant_id = d.tenant_id AND b.base_index_version_id = d.index_version_id
     LIMIT 1;
    IF FOUND THEN
        RAISE EXCEPTION 'index version % still reads the passages of this version', version
            USING ERRCODE = 'object_in_use',
                  HINT = 'Set MUNARIUM_INDEX_CHANGED_ROWS_FROM=off and build the collection again. That version then holds all its passages.';
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER base_chunk_delete AFTER DELETE ON collection_chunks
    REFERENCING OLD TABLE AS removed_chunks FOR EACH STATEMENT EXECUTE FUNCTION keep_base_passages();
