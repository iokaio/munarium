-- SPDX-License-Identifier: Apache-2.0
-- Keep the v2 signature, owner and EXECUTE grants for both generations of
-- Server and for ready=true in cq_enqueue_v3. A call already running the
-- old body can share a round with a new one during rollout. The reservation
-- order (fair_round, seq) uses seq to break that tie.
CREATE OR REPLACE FUNCTION cq_source_ready_v2(q BIGINT, me UUID, inv TEXT)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    tenant TEXT;
    scope_key BIGINT;
    next_round BIGINT;
    candidate BIGINT;
BEGIN
    SELECT tenant_id INTO tenant FROM cq_run WHERE invocation_id=inv AND queue_id=q
        AND owner=me AND state='waiting' AND NOT source_ready FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;

    -- No tenant row or first-insert conflict. Reserve just one turn without
    -- waiting for the commit of another readiness. A busy key (including a
    -- hash collision) or a rollback may leave a gap. No reader needs a
    -- contiguous prefix.
    scope_key := hashtextextended('cq-ready/' || q || '/' || tenant, 0);
    LOOP
        -- VOLATILE at READ COMMITTED gives this separate statement a fresh
        -- snapshot after the try-lock. An earlier holder can have committed
        -- between our first read and successful acquisition of its key.
        SELECT 1+greatest(p.highest,(SELECT max(fair_round) FROM cq_run
            WHERE queue_id=q AND tenant_id=tenant AND fair_round IS NOT NULL))
            INTO STRICT next_round FROM cq_progress p WHERE p.queue_id=q;
        EXIT WHEN candidate IS NOT NULL AND candidate >= next_round;
        candidate := next_round;
        WHILE NOT pg_try_advisory_xact_lock(hashtextextended(candidate::text, scope_key)) LOOP
            candidate := candidate+1;
        END LOOP;
    END LOOP;

    UPDATE cq_run SET source_ready=true,fair_round=candidate WHERE invocation_id=inv
        AND wait_end>clock_timestamp() AND EXISTS (SELECT FROM cq_gate WHERE queue_id=q AND enabled);
    RETURN FOUND;
END;
$$;

-- Both audit tables have non-null tenants and a global invocation primary
-- key. Keep both tenant checks as filters. On a newly created database
-- cached plans can otherwise scan two whole tenant histories for one run.
CREATE OR REPLACE FUNCTION cq_finish_v2(q BIGINT, inv TEXT, me UUID, n BIGINT, expected TEXT,
    boot UUID, offer BIGINT, uncertain BOOLEAN)
RETURNS void LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
BEGIN
    SELECT * INTO STRICT r FROM cq_run WHERE queue_id=q AND invocation_id=inv
       AND owner=me AND gen=n AND state=expected AND state<>'cleanup'
       AND worker IS NOT DISTINCT FROM boot AND ticket IS NOT DISTINCT FROM offer FOR UPDATE;
    IF NOT EXISTS (SELECT 1 FROM mcp_compute_completions c JOIN mcp_invocations i
                       USING (invocation_id)
                    WHERE c.invocation_id=inv AND i.outcome IS NOT NULL
                      AND c.tenant_id IS NOT DISTINCT FROM r.tenant_id
                      AND i.tenant_id IS NOT DISTINCT FROM r.tenant_id
                      AND c.evidence_id=r.evidence_id AND c.artifact_hash=r.artifact_hash
                      AND c.program_sha256=r.program_sha256
                      AND (c.outcome<>'completed' OR (r.state='sealed' AND r.run_end>clock_timestamp())))
    THEN RAISE EXCEPTION 'compute completion unavailable'; END IF;
    IF r.state='sealed' AND uncertain IS NOT FALSE THEN
        UPDATE cq_run SET state='cleanup',expire_at=run_end+interval '2 seconds'
         WHERE invocation_id=inv;
    ELSE
        DELETE FROM cq_run WHERE invocation_id=inv;
    END IF;
END;
$$;
