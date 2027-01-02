-- SPDX-License-Identifier: Apache-2.0
-- A SQL function plans both arms without the collection value. Even a request
-- for captured metadata then locks every collection_chunks partition. Keep
-- that path independent of chunks. For legacy versions plan with this key
-- on every call, including after PostgreSQL would consider a generic plan.
CREATE OR REPLACE FUNCTION matching_index_sources(
    tenant text, collection text, version_id text, restriction jsonb
) RETURNS SETOF text LANGUAGE plpgsql STABLE STRICT AS $function$
DECLARE
    legacy boolean := (restriction->>'legacy')::boolean;
    prefixes text[] := ARRAY(SELECT jsonb_array_elements_text(restriction->'prefixes'));
    media text[] := ARRAY(SELECT jsonb_array_elements_text(restriction->'media'));
    wanted_source text := restriction->>'source';
    wanted_digest text := restriction->>'digest';
BEGIN
    IF NOT legacy THEN
        RETURN QUERY
        SELECT s.source_id
          FROM index_filter_sources s
         WHERE s.tenant_id = tenant AND s.index_version_id = version_id
           AND (cardinality(prefixes) = 0 OR s.source_path ^@ ANY(prefixes))
           AND (cardinality(media) = 0 OR s.media_type = ANY(media))
           AND (wanted_source IS NULL OR (s.source_id = wanted_source AND s.source_hash = wanted_digest));
    ELSIF legacy AND cardinality(media) = 0 THEN
        -- Legacy facts have no media type. Keep the old DISTINCT over the
        -- full fact so that paths and hashes remain part of its identity.
        RETURN QUERY EXECUTE $legacy$
            SELECT source_id FROM (
                SELECT DISTINCT c.source_id, p.source_path, c.source_hash
                  FROM collection_chunks c LEFT JOIN chunk_provenance p
                    USING (tenant_id, index_version_id, chunk_id)
                 WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $3
            ) AS facts
            WHERE (cardinality($4) = 0 OR source_path ^@ ANY($4))
              AND ($5 IS NULL OR (source_id = $5 AND source_hash = $6))
        $legacy$ USING tenant, collection, version_id, prefixes, wanted_source, wanted_digest;
    END IF;
END;
$function$;
