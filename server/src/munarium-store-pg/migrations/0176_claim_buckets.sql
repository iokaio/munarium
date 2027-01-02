-- SPDX-License-Identifier: Apache-2.0
-- 0176: claims are divided by a bucket of their lineage root. This migration
-- adds the rules of the bucket and an append that knows them. The column and the
-- division come after the upgrade, beside the running Servers and after the last
-- older one (munarium-store-pg/src/claim_parts.rs). Server 1.6 keeps
-- SELECT * FROM claims prepared, and that fails once the table has another
-- column. Until then every claim is in bucket 0.
--
-- THE TWO RULES BELOW MUST NEVER CHANGE. Stored claims depend on them.
--
-- The bucket of a root is the number in the first two bytes of the SHA-256 of
-- its ID in UTF-8, the first byte high. 0 is taken as 1.
-- Example: memv-0123456789abcdef0123456789abcdef has bucket 15742.
CREATE FUNCTION lineage_bucket(root text) RETURNS integer
LANGUAGE sql STABLE STRICT PARALLEL SAFE AS $$
    SELECT greatest(1, get_byte(h, 0) * 256 + get_byte(h, 1))
      FROM (SELECT sha256(convert_to(root, 'UTF8')) AS h) AS hashed
$$;

-- The ID of a claim outside bucket 0 is claim- and a UUID of version 8 in 32
-- lower-case hexadecimal digits: 4 for the bucket, 8 for the time, then the
-- digits of the version and the variant among random ones. The time is the last
-- 32 bits of the seconds since 1970 and begins again in 2106. It only puts new
-- claims side by side in the index, and nothing reads it.
-- Every other ID is in bucket 0. An ID of this form for bucket 0 is not valid
-- and gives -1. claim_buckets.rs has the same rule.
CREATE FUNCTION claim_bucket(id text) RETURNS integer
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE AS $$
    SELECT CASE WHEN id COLLATE "C" ~ '^claim-[0-9a-f]{12}8[0-9a-f]{3}[89ab][0-9a-f]{15}$'
                THEN coalesce(nullif(('x' || substr(id, 7, 4))::bit(16)::integer, 0), -1)
                ELSE 0 END
$$;

-- Whether bucket 0 can have claims of this root. Given when the root is made and
-- never changed: a root has it from before the table was divided, or from an
-- older Server.
ALTER TABLE lineage_heads ADD COLUMN in_bucket_0 boolean NOT NULL DEFAULT true;

-- append_claims of 0150 for this and later Servers. That one stays for older
-- Servers, and its comments hold here too. The differences:
-- * `parts` are the tables that hold the claims of this root. Only these are
--   read, so that an append does not lock the other parts.
-- * The outcome 'parts' says that the table is divided and the caller does not
--   know it. Its IDs are of the old form. It makes new ones.
-- * It locks the table before its parts, as every change of the table does. In
--   the other order each could wait for the other one.
-- * The highest number of each version is looked up at the end of an index.
--   0150 reads the numbers of all claims of the version.
CREATE FUNCTION append_claims_in_parts(
    for_tenant text, for_version text, root text, chain text[],
    expected_head bigint, expected_policy jsonb, parts text[],
    ids text[], bodies jsonb[], claim_types text[], subjects text[], keys text[],
    claim_values text[], scope_paths text[], statuses text[], provenances text[],
    superseded text[], entity_ids text[], evidences jsonb[], confidences float8[],
    shape_refs text[], origins jsonb[],
    rule_ids text[], severities text[], messages text[], finding_scopes text[], details jsonb[],
    OUT outcome text, OUT head bigint, OUT first_seq bigint, OUT missing_id text)
LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
#variable_conflict use_column
DECLARE
    given bigint;
    policy jsonb;
    next_number numeric;
    own text;
    own_bucket integer := 0;
    claim record;
    finding record;
BEGIN
    SELECT greatest(h.current_seq, h.other_seq) INTO given FROM lineage_heads h
     WHERE h.tenant_id = for_tenant AND h.lineage_root_id = root FOR UPDATE;
    IF NOT FOUND THEN outcome := 'no_root'; RETURN; END IF;

    LOCK TABLE ONLY claims IN ROW EXCLUSIVE MODE;
    IF parts <> ARRAY['claims'] THEN
        own_bucket := lineage_bucket(root);
    ELSIF (SELECT c.relkind = 'p' FROM pg_class c WHERE c.oid = 'claims'::regclass) THEN
        outcome := 'parts'; RETURN;
    END IF;
    SELECT '(' || string_agg(format('SELECT * FROM %I', p), ' UNION ALL ') || ')'
      INTO own FROM unnest(parts) AS p;

    -- What a read of this version sees. Other versions have their own head.
    EXECUTE format(
        'SELECT max(n.seq) FROM unnest($2) AS v(id) CROSS JOIN LATERAL (
             SELECT max(c.seq) AS seq FROM %s AS c
              WHERE c.tenant_id = $1 AND c.version_id = v.id) AS n', own)
       INTO head USING for_tenant, chain;
    head := greatest(
        coalesce(head, 0),
        coalesce((SELECT max(a.seq) FROM anchors a
                   WHERE a.tenant_id = for_tenant AND a.version_id = ANY(chain)), 0),
        coalesce((SELECT max(greatest(p.seq, coalesce(p.fulfilled_seq, 0))) FROM promises p
                   WHERE p.tenant_id = for_tenant AND p.version_id = ANY(chain)), 0),
        coalesce((SELECT max(m.seq) FROM mesh_counters m
                   WHERE m.tenant_id = for_tenant AND m.version_id = ANY(chain)), 0));
    IF expected_head <> head THEN outcome := 'conflict'; RETURN; END IF;

    -- New numbers are above every number of the lineage.
    given := greatest(given, head);
    next_number := given::numeric + cardinality(ids);
    IF next_number > 9223372036854775807 THEN outcome := 'range'; RETURN; END IF;
    PERFORM set_config('munarium.governance_writer', '1', true);

    IF cardinality(array_remove(superseded, NULL)) > 0 THEN
        EXECUTE format(
            'SELECT s.id FROM unnest($2) WITH ORDINALITY AS s(id, place)
              WHERE s.id IS NOT NULL AND NOT EXISTS (
                    SELECT FROM %s AS c
                     WHERE c.tenant_id = $1 AND c.id = s.id AND c.version_id = ANY($3))
              ORDER BY s.place LIMIT 1', own)
           INTO missing_id USING for_tenant, superseded, chain;
        IF missing_id IS NOT NULL THEN outcome := 'no_claim'; RETURN; END IF;
    END IF;

    -- The Server built the events from these two fields.
    SELECT CASE WHEN v.metadata->'governance_policy' IS NOT NULL THEN jsonb_build_object(
               'governance_policy', v.metadata->'governance_policy',
               'governance_revision', v.metadata->'governance_revision') END
      INTO policy FROM memory_versions v WHERE v.tenant_id = for_tenant AND v.id = for_version;
    IF NOT FOUND OR policy IS DISTINCT FROM expected_policy THEN outcome := 'policy'; RETURN; END IF;

    first_seq := given + 1;
    FOR claim IN
        SELECT * FROM unnest(ids, bodies, claim_types, subjects, keys, claim_values, scope_paths,
                             statuses, provenances, superseded, entity_ids, evidences, confidences,
                             shape_refs, origins)
                 WITH ORDINALITY AS c(id, body, claim_type, subject, key, value, scope_path,
                             status, provenance, supersedes_id, entity_id, evidence, confidence,
                             shape_ref, origin, place)
         ORDER BY place
    LOOP
        INSERT INTO ledger_events (tenant_id, version_id, seq, event_type, body)
        VALUES (for_tenant, for_version, given + claim.place, 'claim.appended',
                claim.body || jsonb_build_object('observed_head', head));
        IF own_bucket = 0 THEN
            -- The table need not have the column yet.
            INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value,
                                scope_path, status, provenance, supersedes_id, entity_id,
                                evidence, confidence, shape_ref, origin)
            VALUES (for_tenant, claim.id, for_version, given + claim.place, claim.claim_type,
                    claim.subject, claim.key, claim.value, claim.scope_path, claim.status,
                    claim.provenance, claim.supersedes_id, claim.entity_id, claim.evidence,
                    claim.confidence, claim.shape_ref, claim.origin);
        ELSE
            INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value,
                                scope_path, status, provenance, supersedes_id, entity_id,
                                evidence, confidence, shape_ref, origin, bucket)
            VALUES (for_tenant, claim.id, for_version, given + claim.place, claim.claim_type,
                    claim.subject, claim.key, claim.value, claim.scope_path, claim.status,
                    claim.provenance, claim.supersedes_id, claim.entity_id, claim.evidence,
                    claim.confidence, claim.shape_ref, claim.origin, own_bucket);
        END IF;
    END LOOP;
    UPDATE lineage_heads h SET current_seq = greatest(h.current_seq, next_number::bigint)
     WHERE h.tenant_id = for_tenant AND h.lineage_root_id = root;
    FOR finding IN
        SELECT * FROM unnest(rule_ids, severities, messages, finding_scopes, details)
                 WITH ORDINALITY AS f(rule_id, severity, message, scope_path, detail, place)
         ORDER BY place
    LOOP
        INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message, scope_path, detail)
        VALUES (for_tenant, for_version, next_number::bigint, finding.rule_id, finding.severity,
                finding.message, finding.scope_path, finding.detail);
    END LOOP;
    outcome := 'ok';
END;
$$;
