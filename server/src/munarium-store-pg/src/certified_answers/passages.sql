-- SPDX-License-Identifier: Apache-2.0
-- Every passage the recipient would get, and every uncited passage used by
-- the model, must still exist in the original collection at this exact pin.
-- passages_in_parts.sql answers for the versions that have an entry there.
WITH wanted AS (
    SELECT * FROM jsonb_to_recordset($2) AS p(
        collection_id text, index_version text, source_id text, source_path text,
        source_hash text, chunk_id text, body text
    )
)
SELECT jsonb_build_array(v.xmin::text, b.xmin::text, s.xmin::text, k.xmin::text,
                         r.xmin::text, k.source_id, k.chunk_id)
FROM wanted p
JOIN index_versions v ON v.tenant_id=$1 AND v.collection_id=p.collection_id
    AND v.id=p.index_version AND v.active
JOIN collection_sources b ON b.tenant_id=$1 AND b.collection_id=p.collection_id AND b.source_id=p.source_id
JOIN sources s ON s.tenant_id=$1 AND s.source_id=p.source_id
    AND s.filename=p.source_path AND s.content_hash=p.source_hash
JOIN collection_chunks k ON k.tenant_id=$1 AND k.collection_id=p.collection_id
    AND k.index_version_id=ANY(ARRAY[p.index_version,(SELECT passage_base($1,p.index_version))]) AND k.chunk_id=p.chunk_id
    AND (k.index_version_id=p.index_version OR NOT EXISTS (
        SELECT FROM index_version_replaced x
         WHERE x.tenant_id=$1 AND x.index_version_id=p.index_version AND x.source_id=p.source_id))
    AND k.source_id=p.source_id AND k.source_hash=p.source_hash AND k.text=p.body
LEFT JOIN source_retention r ON r.tenant_id=$1 AND r.source_id=p.source_id
WHERE k.collection_id = ANY($3::text[])
    AND NOT EXISTS (SELECT FROM index_passage_places w
        WHERE w.tenant_id=$1 AND w.index_version_id=p.index_version)
    AND NOT COALESCE(r.denied OR r.hold OR r.cleanup_state='completed',false)
    AND NOT collection_retention_denied($1,p.collection_id,v.manifest->'retention_exclusions')
ORDER BY p.collection_id,p.index_version,p.chunk_id
FOR SHARE OF v,b,s,k
