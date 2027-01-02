-- SPDX-License-Identifier: Apache-2.0
-- Only installed in the harness's disposable cluster. A single admission
-- and a single finish each include both the audit and queue writes.
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;

CREATE FUNCTION trial_prepare(job text, tenant text, principal text, actor uuid)
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO mcp_invocations(invocation_id,tenant_id,uid,token_jti,request_id,
        tool,protocol_version,form,instance_id)
    VALUES(job,tenant,'reader',principal,job,'compute_evidence','v2','compute_run','fixture');
    PERFORM cq_prepare_v2(1,actor,job,'e','a','p',512,30000);
END;
$$;

CREATE FUNCTION trial_finish(job text, actor uuid, generation bigint,
    boot uuid, offer bigint, outcome_name text)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    r cq_run%ROWTYPE;
    success boolean := outcome_name='completed';
BEGIN
    SELECT * INTO STRICT r FROM cq_run WHERE invocation_id=job AND owner=actor
        AND gen=generation FOR UPDATE;
    -- Match the coarse invocation summary written by the store. The
    -- completion below retains the specific reason for a withheld result.
    UPDATE mcp_invocations SET outcome=CASE
        WHEN outcome_name IN ('completed','refused') THEN outcome_name ELSE 'withheld' END,
        outcome_status=CASE WHEN success THEN 200 ELSE 503 END, outcome_at=clock_timestamp()
        WHERE invocation_id=job AND tenant_id IS NOT DISTINCT FROM r.tenant_id AND outcome IS NULL;
    IF NOT FOUND THEN RAISE EXCEPTION 'completion already exists'; END IF;
    INSERT INTO mcp_compute_completions(invocation_id,tenant_id,evidence_id,
        artifact_hash,program_sha256,result_sha256,worker,fuel_used,peak_memory_bytes,
        rows_read,worker_ms,elapsed_ms,outcome)
    VALUES(job,r.tenant_id,r.evidence_id,r.artifact_hash,r.program_sha256,
        CASE WHEN success THEN 'r' END, CASE WHEN success THEN 'w' END,
        CASE WHEN success THEN 1 END, CASE WHEN success THEN 1 END,
        CASE WHEN success THEN 1 END, CASE WHEN success THEN 1 END,
        greatest(0,extract(epoch FROM (clock_timestamp()-r.created_at))*1000)::bigint,
        outcome_name);
    PERFORM cq_finish_v2(1,job,actor,generation,r.state,boot,offer,r.state='sealed');
END;
$$;

CREATE FUNCTION trial_consistent() RETURNS boolean LANGUAGE sql AS $$
    SELECT NOT EXISTS (
        SELECT FROM cq_place p FULL JOIN
            (SELECT queue_id,place FROM cq_run WHERE place IS NOT NULL) r USING(queue_id,place)
        WHERE p.occupied IS DISTINCT FROM (r.place IS NOT NULL)
    ) AND NOT EXISTS (
        SELECT FROM mcp_invocations i LEFT JOIN mcp_compute_completions c
          USING(invocation_id,tenant_id) LEFT JOIN cq_run r USING(invocation_id,tenant_id)
        WHERE i.form='compute_run' AND (
            i.outcome IS DISTINCT FROM CASE
                WHEN c.invocation_id IS NULL THEN NULL
                WHEN c.outcome IN ('completed','refused') THEN c.outcome
                ELSE 'withheld' END OR
            (c.invocation_id IS NULL) IS DISTINCT FROM
                (r.invocation_id IS NOT NULL AND r.state<>'cleanup'))
    ) AND NOT EXISTS (SELECT FROM mcp_compute_programs)
$$;
