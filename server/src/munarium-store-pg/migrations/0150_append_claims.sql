-- SPDX-License-Identifier: Apache-2.0
-- Append claims with their events and findings in one statement, so that the
-- lock of a lineage is not held across an exchange for each of them. Run it
-- at READ COMMITTED: each statement inside then sees what was committed while
-- it waited for the lock. Any outcome but 'ok' has written no row, and the
-- caller rolls back. The transaction is marked as a governance writer.
-- Never replace a function used by an older Server during a rolling change.
-- The body of each event comes from the Server without observed_head. Tenant,
-- version, numbers and observed_head are set here.
CREATE FUNCTION append_claims(
    for_tenant text, for_version text, root text, chain text[],
    expected_head bigint, expected_policy jsonb,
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
    claim record;
    finding record;
BEGIN
    SELECT greatest(h.current_seq, h.other_seq) INTO given FROM lineage_heads h
     WHERE h.tenant_id = for_tenant AND h.lineage_root_id = root FOR UPDATE;
    IF NOT FOUND THEN outcome := 'no_root'; RETURN; END IF;

    -- What a read of this version sees. Other versions have their own head.
    head := greatest(
        coalesce((SELECT max(c.seq) FROM claims c
                   WHERE c.tenant_id = for_tenant AND c.version_id = ANY(chain)), 0),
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

    SELECT s.id INTO missing_id FROM unnest(superseded) WITH ORDINALITY AS s(id, place)
     WHERE s.id IS NOT NULL AND NOT EXISTS (
           SELECT FROM claims c WHERE c.tenant_id = for_tenant AND c.id = s.id AND c.version_id = ANY(chain))
     ORDER BY s.place LIMIT 1;
    IF FOUND THEN outcome := 'no_claim'; RETURN; END IF;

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
        INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value,
                            scope_path, status, provenance, supersedes_id, entity_id,
                            evidence, confidence, shape_ref, origin)
        VALUES (for_tenant, claim.id, for_version, given + claim.place, claim.claim_type,
                claim.subject, claim.key, claim.value, claim.scope_path, claim.status,
                claim.provenance, claim.supersedes_id, claim.entity_id, claim.evidence,
                claim.confidence, claim.shape_ref, claim.origin);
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
