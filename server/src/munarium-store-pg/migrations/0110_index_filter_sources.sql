-- SPDX-License-Identifier: Apache-2.0
-- NULL marks an index that has never captured source metadata. An empty
-- collection can have a recorded digest and no source rows.
ALTER TABLE index_versions ADD COLUMN filter_sources_sha256 text;

CREATE TABLE index_filter_sources (
    tenant_id text NOT NULL,
    index_version_id text NOT NULL,
    source_id text NOT NULL,
    source_path text NOT NULL,
    media_type text NOT NULL,
    source_hash text NOT NULL,
    PRIMARY KEY (tenant_id, index_version_id, source_id),
    FOREIGN KEY (tenant_id, index_version_id)
        REFERENCES index_versions (tenant_id, id) ON DELETE CASCADE
);

-- The caller checks access and fixes the version and metadata availability
-- before either candidate leg. Keep the same selection for datastore reads.
-- PostgreSQL's ^@ is starts_with, so percent and underscore are literal.
CREATE FUNCTION matching_index_sources(
    tenant text, collection text, version_id text, restriction jsonb
) RETURNS SETOF text LANGUAGE sql STABLE STRICT AS $$
    WITH requested AS MATERIALIZED (
        SELECT ARRAY(SELECT jsonb_array_elements_text(restriction->'prefixes')) AS prefixes,
               ARRAY(SELECT jsonb_array_elements_text(restriction->'media')) AS media,
               restriction->>'source' AS source, restriction->>'digest' AS digest
    ), facts AS (
        SELECT s.source_id, s.source_path, s.media_type, s.source_hash
          FROM index_filter_sources s
         WHERE NOT (restriction->>'legacy')::boolean
           AND s.tenant_id = tenant AND s.index_version_id = version_id
        UNION ALL
        SELECT DISTINCT c.source_id, p.source_path, NULL, c.source_hash
          FROM collection_chunks c LEFT JOIN chunk_provenance p
            USING (tenant_id, index_version_id, chunk_id)
         WHERE (restriction->>'legacy')::boolean
           AND c.tenant_id = tenant AND c.collection_id = collection AND c.index_version_id = version_id
    )
    SELECT source_id FROM facts, requested
     WHERE (cardinality(prefixes) = 0 OR source_path ^@ ANY(prefixes))
       AND (cardinality(media) = 0 OR media_type = ANY(media))
       AND (source IS NULL OR (source_id = source AND source_hash = digest))
$$;
