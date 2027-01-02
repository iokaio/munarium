-- SPDX-License-Identifier: Apache-2.0
-- As passages.sql, for versions with their passages only in the parts of their
-- index. Such a version never changes, and Server checks the bytes of a part
-- before it reads them. The text is therefore not compared. The stamp names the
-- artifact that serves the version. Another one, or reported damage to one of
-- its parts, ends the use of the certificate. So does a part that is no longer
-- verified, because then nobody can read the passage.
WITH wanted AS (
    SELECT * FROM jsonb_to_recordset($2) AS p(
        collection_id text, index_version text, source_id text, source_path text,
        source_hash text, chunk_id text
    )
)
SELECT jsonb_build_array(v.xmin::text, b.xmin::text, s.xmin::text, f.xmin::text,
                         r.xmin::text, h.artifact_id, h.generation, p.chunk_id)
FROM wanted p
JOIN index_versions v ON v.tenant_id=$1 AND v.collection_id=p.collection_id
    AND v.id=p.index_version AND v.active
JOIN index_passage_places w ON w.tenant_id=$1 AND w.index_version_id=p.index_version
JOIN index_artifact_bindings h ON h.tenant_id=$1 AND h.index_version_id=p.index_version
    AND h.slot='serving'
JOIN index_artifacts a ON a.tenant_id=$1 AND a.index_version_id=p.index_version
    AND a.artifact_id=h.artifact_id AND a.state='verified'
JOIN collection_sources b ON b.tenant_id=$1 AND b.collection_id=p.collection_id AND b.source_id=p.source_id
JOIN sources s ON s.tenant_id=$1 AND s.source_id=p.source_id
    AND s.filename=p.source_path AND s.content_hash=p.source_hash
JOIN index_filter_sources f ON f.tenant_id=$1 AND f.index_version_id=p.index_version
    AND f.source_id=p.source_id AND f.source_hash=p.source_hash
    AND p.chunk_id=p.source_id || substring(p.chunk_id FROM '#(?:0|[1-9][0-9]{0,9})$')
    AND f.passages>substring(p.chunk_id FROM '#([0-9]{1,10})$')::bigint
LEFT JOIN source_retention r ON r.tenant_id=$1 AND r.source_id=p.source_id
WHERE NOT COALESCE(r.denied OR r.hold OR r.cleanup_state='completed',false)
    AND NOT collection_retention_denied($1,p.collection_id,v.manifest->'retention_exclusions')
    AND NOT EXISTS (
        SELECT FROM index_artifact_members m
          LEFT JOIN index_artifacts part ON part.tenant_id=$1
           AND part.index_version_id=m.part_index_version_id AND part.artifact_id=m.part_artifact_id
         WHERE m.tenant_id=$1 AND m.index_version_id=h.index_version_id
           AND m.artifact_id=h.artifact_id AND part.state IS DISTINCT FROM 'verified')
    AND NOT EXISTS (
        SELECT FROM artifact_integrity_pins d
         WHERE d.tenant_id=$1 AND d.active_incident_id IS NOT NULL
           AND (d.index_version_id=h.index_version_id AND d.artifact_id=h.artifact_id
                OR EXISTS (SELECT FROM index_artifact_members m
                            WHERE m.tenant_id=$1 AND m.index_version_id=h.index_version_id
                              AND m.artifact_id=h.artifact_id
                              AND m.part_index_version_id=d.index_version_id
                              AND m.part_artifact_id=d.artifact_id)))
ORDER BY p.collection_id,p.index_version,p.chunk_id
FOR SHARE OF v,w,h,a,b,s,f
