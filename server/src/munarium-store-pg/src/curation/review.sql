-- SPDX-License-Identifier: Apache-2.0
-- Authorize and filter before LIMIT. Only a single-item request loads content.
WITH eligible AS MATERIALIZED (
    SELECT c.id,c.name
    FROM collections c
    WHERE c.tenant_id=$1 AND c.status='active'
      AND ($2 OR (c.access_level <= $3 AND c.compartments <@ $4::text[]))
      AND NOT collection_retention_denied(c.tenant_id,c.id,(
          SELECT manifest->'retention_exclusions' FROM index_versions
           WHERE tenant_id=c.tenant_id AND collection_id=c.id AND active))
), curation AS (
    SELECT r.*,r.record #> '{content,answer}' AS answer,
           r.record #> '{content,vocabulary}' AS proposal,
           CASE WHEN kind='query' THEN 'flag' ELSE 'proposal' END AS category
      FROM curation_records r
     WHERE r.tenant_id=$1 AND cardinality($17::bigint[])>0 AND r.id=ANY($17)
       AND r.record #>> '{content,answer,feedback,link,withdraws}' IS NULL
       AND r.record #>> '{content,vocabulary,link,withdraws}' IS NULL
), subjects(id,kind,version_id,author,author_kind,collections,ended_by,subject,verified) AS (
    SELECT 'dispute-'||c.id,'dispute',c.version_id,NULL::text,NULL::jsonb,ARRAY[]::text[],
           CASE WHEN EXISTS(SELECT FROM claims s WHERE s.tenant_id=$1 AND s.supersedes_id=c.id)
                THEN 'superseded' END,
           CASE WHEN $7::text IS NOT NULL THEN jsonb_build_object(
               'id',c.id,'version_id',c.version_id,'seq',c.seq,'claim_type',c.claim_type,
               'subject',c.subject,'key',c.key,'value',c.value,'scope_path',c.scope_path,
               'status',c.status,'provenance',c.provenance,'supersedes_id',c.supersedes_id,
               'entity_id',c.entity_id,'evidence',c.evidence,'confidence',c.confidence,
               'shape_ref',c.shape_ref) || CASE WHEN c.origin IS NULL THEN '{}'::jsonb
                   ELSE jsonb_build_object('origin',c.origin) END END,
           $14::bigint IS NULL AND EXISTS(
               SELECT FROM claims s WHERE s.tenant_id=$1 AND s.id=$13 AND s.supersedes_id=c.id)
      FROM claims c
     WHERE $2 AND c.tenant_id=$1 AND cardinality($6::text[])>0 AND c.id=ANY($6) AND c.status='disputed'
    UNION ALL
    SELECT 'finding-'||g.finding_id,'finding',g.version_id,NULL,NULL,ARRAY[]::text[],NULL,
           CASE WHEN $7 IS NOT NULL THEN jsonb_build_object('seq',g.seq,
                'finding',jsonb_build_object('rule_id',g.rule_id,'severity',g.severity,
                   'message',g.message,'scope_path',g.scope_path,'detail',g.detail)) END,false
      FROM gate_findings g WHERE $2 AND g.tenant_id=$1 AND cardinality($16::bigint[])>0 AND g.finding_id=ANY($16)
    UNION ALL
    SELECT 'certification-'||z.id,'certification',NULL,z.reviewer,to_jsonb(z.reviewer_kind),
           z.collections,NULL,CASE WHEN $7 IS NOT NULL THEN jsonb_build_object('id',z.id) END,false
      FROM certified_answers z
     WHERE z.tenant_id=$1 AND z.id=ANY($18::bigint[]) AND z.state='invalid' AND z.reviewed_at IS NOT NULL
       AND NOT EXISTS (SELECT FROM unnest(z.collections) c(id) WHERE NOT EXISTS(
           SELECT FROM collections k WHERE k.tenant_id=$1 AND k.id=c.id AND k.status='active'
               AND ($2 OR (k.access_level<=$3 AND k.compartments <@ $4::text[]))))
    UNION ALL
    SELECT r.category||'-'||r.id,r.category,NULL,r.author,r.record->'author_kind',
           CASE WHEN r.kind='vocabulary' THEN ARRAY[r.collection_id] ELSE searched.ids END,
           ending.cause,
           CASE WHEN $7 IS NOT NULL AND ending.cause IS NULL THEN r.record END,
           $13::text IS NULL AND r.kind='vocabulary' AND EXISTS(
              SELECT FROM collection_vocabularies v WHERE v.tenant_id=$1 AND v.collection_id=r.collection_id
                AND v.revision=$14 AND v.revision > (r.proposal->>'revision')::bigint)
      FROM curation r
      LEFT JOIN LATERAL (
        SELECT array_agg(e.id ORDER BY n.ord) AS ids, bool_and(e.id IS NOT NULL) AS allowed
          FROM jsonb_array_elements_text(r.answer->'collections_searched') WITH ORDINALITY n(name,ord)
          LEFT JOIN eligible e ON e.name=n.name
      ) searched ON r.kind='query'
      LEFT JOIN LATERAL (
         SELECT max(CASE WHEN x.record #>> '{content,answer,feedback,link,withdraws}' IS NOT NULL
                        OR x.record #>> '{content,vocabulary,link,withdraws}' IS NOT NULL
                        THEN 'withdrawn' ELSE 'corrected' END) AS cause
           FROM curation_records x
          WHERE x.tenant_id=$1 AND COALESCE(
            x.record #>> '{content,answer,feedback,link,withdraws}',
            x.record #>> '{content,vocabulary,link,withdraws}',
            x.record #>> '{content,answer,feedback,link,corrects}',
            x.record #>> '{content,vocabulary,link,corrects}')=r.id::text
      ) ending ON true
     WHERE (r.kind='vocabulary' AND EXISTS(SELECT FROM eligible WHERE id=r.collection_id))
        OR (r.kind='query' AND searched.allowed
            AND ($5::text[] IS NULL OR split_part(r.answer->>'runbook_ref','@',1)=ANY($5))
            AND EXISTS(SELECT FROM sessions s
                     WHERE s.tenant_id=$1 AND s.id=r.session_id AND s.uid=r.author
                       AND (EXISTS(SELECT FROM session_turns t
                              WHERE t.tenant_id=$1 AND t.session_id=r.session_id
                                AND t.ordinal=r.ordinal AND t.uid=r.author)
                         -- A flag outlives a turn that the retention has removed.
                         OR (s.last_turn_at IS NOT NULL AND EXISTS(
                            SELECT FROM session_range_removals m
                             WHERE m.removed_at IS NOT NULL AND s.id>=m.from_id AND s.id<m.to_id)))
                       AND s.state<>'expired'
                       AND (s.state<>'open' OR $15::float8=0 OR
                            COALESCE(s.last_turn_at,s.created_at)>=now()-make_interval(secs=>$15)))
            AND NOT EXISTS(
               SELECT FROM source_retention d WHERE d.tenant_id=$1 AND d.denied AND d.source_id IN (
                  SELECT jsonb_array_elements_text(r.answer->'source_ids')
                  UNION ALL SELECT c->>'source_id' FROM jsonb_array_elements(r.answer->'citations') c)))
), items AS (
    SELECT s.*,a.record AS latest,
       CASE WHEN s.ended_by IS NOT NULL THEN 'ended'
            WHEN a.record->>'action'='decide' THEN 'decided'
            WHEN a.record->>'action'='assign' THEN 'assigned'
            ELSE 'unassigned' END AS status
      FROM subjects s
      LEFT JOIN LATERAL (
          SELECT record FROM review_actions
           WHERE tenant_id=$1 AND item=s.id ORDER BY head DESC LIMIT 1
      ) a ON true
     WHERE ($7 IS NULL OR s.id=$7)
       AND ($9::text IS NULL OR s.kind=$9)
       AND ($10::text IS NULL OR $10=ANY(s.collections))
       AND ($12::text IS NULL OR (a.record->>'action'='assign' AND a.record->>'actor'=$12))
)
SELECT * FROM items
 WHERE $7 IS NOT NULL OR $11::text='all' OR status=$11
    OR (COALESCE($11,'open')='open' AND status IN ('assigned','unassigned'))
 ORDER BY kind COLLATE "C",
          CASE WHEN kind<>'dispute' THEN split_part(id,'-',2)::bigint END,
          id COLLATE "C" LIMIT $8
