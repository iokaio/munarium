-- SPDX-License-Identifier: Apache-2.0
-- Read a bounded set of native keys in the same snapshot as review.sql.
-- Only the last visible item can become a public cursor. A batch may contain
-- no visible rows, in which case the next internal seek still advances.
-- Only a current assignment or decision can match these filters. Choose
-- the latest head before filtering by actor, so a release or reassignment
-- cannot resurrect an earlier assignment. review.sql still checks the live
-- subject, including withdrawals, supersession and the caller's clearance.
WITH mode AS NOT MATERIALIZED (
    SELECT CASE WHEN $9::text='decided' THEN 'decide'
                WHEN $9='assigned' OR $10::text IS NOT NULL THEN 'assign' END AS action
), latest AS (
    SELECT DISTINCT ON (item) item, record->>'action' AS operation, record->>'actor' AS actor
      FROM review_actions
     WHERE tenant_id=$1
     ORDER BY item, head DESC
), acted(kind, number, claim) AS (
    SELECT split_part(item,'-',1),
           CASE WHEN starts_with(item,'dispute-') THEN 0 ELSE split_part(item,'-',2)::bigint END,
           CASE WHEN starts_with(item,'dispute-') THEN substr(item,length('dispute-')+1) ELSE '' END
      FROM latest, mode
     WHERE operation=mode.action
       AND ($10 IS NULL OR (mode.action='assign' AND actor=$10))
), subjects(kind, number, claim) AS (
    (SELECT 'certification'::text,id,''::text FROM certified_answers
      WHERE tenant_id=$1 AND state='invalid' AND reviewed_at IS NOT NULL
        AND ($3::text IS NULL OR $3='certification') AND $4::text COLLATE "C" <= 'certification'
        AND id > CASE WHEN $4='certification' THEN $5::bigint ELSE 0 END
      ORDER BY id LIMIT $7)
    UNION ALL
    (SELECT 'dispute'::text, 0::bigint, id
       FROM claims
      WHERE $2 AND $8 AND tenant_id=$1 AND status='disputed'
        AND ($3::text IS NULL OR $3='dispute') AND $4::text COLLATE "C" <= 'dispute'
        AND id COLLATE "C" > $6::text
      ORDER BY id COLLATE "C" LIMIT $7)
    UNION ALL
    (SELECT 'finding', finding_id, ''
       FROM gate_findings
      WHERE $2 AND $8 AND $9 IS DISTINCT FROM 'ended' AND tenant_id=$1
        AND ($3 IS NULL OR $3='finding') AND $4 COLLATE "C" <= 'finding'
        AND finding_id > CASE WHEN $4='finding' THEN $5::bigint ELSE 0 END
      ORDER BY finding_id LIMIT $7)
    UNION ALL
    (SELECT 'flag', id, ''
       FROM curation_records
      WHERE tenant_id=$1 AND kind='query'
        AND ($3 IS NULL OR $3='flag') AND $4 COLLATE "C" <= 'flag'
        AND id > CASE WHEN $4='flag' THEN $5 ELSE 0 END
      ORDER BY id LIMIT $7)
    UNION ALL
    (SELECT 'proposal', id, ''
       FROM curation_records
      WHERE tenant_id=$1 AND kind='vocabulary'
        AND ($3 IS NULL OR $3='proposal') AND $4 COLLATE "C" <= 'proposal'
        AND id > CASE WHEN $4='proposal' THEN $5 ELSE 0 END
      ORDER BY id LIMIT $7)
), candidates AS (
    SELECT subjects.* FROM subjects, mode WHERE mode.action IS NULL
    UNION ALL
    SELECT acted.* FROM acted, mode
     WHERE mode.action IS NOT NULL
       AND ($3 IS NULL OR kind=$3)
       AND (($2 AND $8) OR kind IN ('flag','proposal','certification'))
       AND ($9 IS DISTINCT FROM 'ended' OR kind<>'finding')
       AND (kind COLLATE "C", number, claim COLLATE "C") > ($4, $5, $6)
)
SELECT kind, number, claim FROM candidates
 ORDER BY kind COLLATE "C", number, claim COLLATE "C" LIMIT $7
