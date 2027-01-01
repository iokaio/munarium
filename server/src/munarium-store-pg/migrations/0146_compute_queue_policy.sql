-- SPDX-License-Identifier: Apache-2.0
-- Existing queues keep their policy until an operator registers the v3
-- inputs while disabled and drained. The physical ranges in 0135 grow only.
-- The new targets govern admission, including while a reduction drains.
ALTER TABLE cq_gate
    ADD COLUMN configured_length INTEGER CHECK (configured_length >= 0),
    ADD COLUMN configured_tenant INTEGER CHECK (configured_tenant >= 0),
    ADD COLUMN configured_token INTEGER CHECK (configured_token >= 0),
    ADD COLUMN per_server INTEGER CHECK (per_server > 0),
    ADD COLUMN waiting_target INTEGER CHECK (waiting_target BETWEEN 1 AND max_waiting),
    ADD COLUMN tenant_target INTEGER CHECK (tenant_target BETWEEN 1 AND waiting_target),
    ADD COLUMN token_target INTEGER CHECK (token_target BETWEEN 1 AND tenant_target)
    CONSTRAINT cq_policy_complete CHECK (
        num_nonnulls(configured_length, configured_tenant, configured_token, per_server,
                     waiting_target, tenant_target, token_target) IN (0,7));

-- Same database clock and grace period as replica_fleet::known_replicas.
-- An orderly sign-off deletes the row. Keep a silent replica for ten
-- minutes after expiry, including when a resize races its next heartbeat.
-- A separate builder group cannot hold MCP requests.
CREATE FUNCTION cq_live_servers_v3(q BIGINT)
RETURNS BIGINT LANGUAGE sql STABLE SET search_path FROM CURRENT AS $$
    SELECT greatest(1,count(*)) FROM server_replica_heartbeats h
    JOIN cq_queue c USING(environment_id)
    WHERE c.queue_id=q AND h.plane<>'builder'
      AND h.expires_at>statement_timestamp()-interval '10 minutes'
$$;

CREATE FUNCTION cq_resize_v3(q BIGINT)
RETURNS TABLE (waiting INTEGER, tenant INTEGER, token INTEGER)
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE
    g cq_gate%ROWTYPE;
    desired INTEGER;
BEGIN
    SELECT * INTO STRICT g FROM cq_gate WHERE queue_id=q AND configured_length IS NOT NULL;
    IF g.configured_length=0 THEN
        desired := (cq_live_servers_v3(q)*g.per_server)::integer;
        -- An explicit share is a floor for the automatic parent.
        desired := greatest(desired,g.configured_tenant,g.configured_token);
    ELSE
        desired := g.configured_length;
    END IF;
    IF desired<>g.waiting_target THEN
        -- Only resize takes the exclusive side. Enqueues share the other side.
        PERFORM pg_advisory_xact_lock(hashtextextended('cq-size/'||q,0));
        SELECT * INTO STRICT g FROM cq_gate WHERE queue_id=q FOR UPDATE;
        IF g.configured_length=0 THEN
            desired := greatest((cq_live_servers_v3(q)*g.per_server)::integer,
                                g.configured_tenant,g.configured_token);
        ELSE
            desired := g.configured_length;
        END IF;
        waiting := desired;
        tenant := coalesce(nullif(g.configured_tenant,0),greatest(1,waiting/4,g.configured_token));
        token := coalesce(nullif(g.configured_token,0),greatest(1,tenant/4));
        UPDATE cq_gate SET waiting_target=waiting,tenant_target=tenant,token_target=token,
               max_waiting=greatest(max_waiting,waiting),tenant_max=greatest(tenant_max,tenant),
               token_max=greatest(token_max,token) WHERE queue_id=q;
        -- 0135 creates places above the prior high water mark. Restore any
        -- retired places in a range that was previously larger.
        INSERT INTO cq_place(queue_id,place)
            SELECT q,n FROM generate_series(g.waiting_target::bigint+1,least(waiting,g.max_waiting)) n
            ON CONFLICT DO NOTHING;
        DELETE FROM cq_place WHERE queue_id=q AND place>waiting AND NOT occupied;
    ELSE
        waiting:=g.waiting_target;
        tenant:=g.tenant_target;
        token:=g.token_target;
    END IF;
    -- A release can commit concurrently with a reduction. The next
    -- heartbeat retires any surplus that was still occupied then.
    IF EXISTS (SELECT FROM cq_place WHERE queue_id=q AND place>waiting AND NOT occupied) THEN
        PERFORM pg_advisory_xact_lock_shared(hashtextextended('cq-size/'||q,0));
        DELETE FROM cq_place p USING cq_gate gate WHERE p.queue_id=q AND gate.queue_id=q
            AND p.place>gate.waiting_target AND NOT p.occupied;
    END IF;
    RETURN NEXT;
END;
$$;

-- Versioned entry point. Keep the v2 allocation order and its numbered
-- tenant and token places, and qualify every lookup by the active range.
CREATE FUNCTION cq_enqueue_v3(q BIGINT, epoch BIGINT, me UUID, inv TEXT,
    kind TEXT, bytes_len BIGINT, ready BOOLEAN, budget_ms INTEGER)
RETURNS TEXT LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    g cq_gate%ROWTYPE;
    r cq_run%ROWTYPE;
    at_time TIMESTAMPTZ;
    until_at TIMESTAMPTZ;
    arrival BIGINT;
    start_at INTEGER;
    pos INTEGER;
    seat INTEGER;
    tok INTEGER;
BEGIN
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('cq-size/'||q,0));
    SELECT * INTO g FROM cq_gate WHERE queue_id=q AND enabled AND policy_epoch=epoch;
    IF NOT FOUND THEN RETURN 'disabled'; END IF;
    SELECT * INTO r FROM cq_run WHERE queue_id=q AND invocation_id=inv
        AND owner=me AND state='preparing' FOR UPDATE;
    IF NOT FOUND OR NOT EXISTS (SELECT FROM cq_owner WHERE queue_id=q
        AND owner=me AND dead_at IS NULL) THEN RETURN 'stale'; END IF;
    IF budget_ms IS NULL OR budget_ms<=0 OR r.expire_at<=clock_timestamp()
       THEN RETURN 'expired'; END IF;
    IF g.waiting_target IS NOT NULL THEN
        -- Existing holders above a reduced range count against the target.
        -- Only affected admissions serialize during this transient state.
        IF EXISTS (SELECT FROM cq_run WHERE queue_id=q AND place>g.waiting_target) THEN
            PERFORM pg_advisory_xact_lock(hashtextextended('cq-drain-wait/'||q,0));
            IF (SELECT count(*) FROM cq_run WHERE queue_id=q AND place IS NOT NULL)>=g.waiting_target
            THEN RETURN 'queue'; END IF;
        END IF;
        IF EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                    AND tenant_place>g.tenant_target) THEN
            PERFORM pg_advisory_xact_lock(hashtextextended(
                jsonb_build_array('cq-drain-tenant',q,r.tenant_id)::text,0));
            IF (SELECT count(*) FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                 AND tenant_place IS NOT NULL)>=g.tenant_target THEN RETURN 'tenant'; END IF;
        END IF;
        IF EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                    AND token_jti=r.token_jti AND token_place>g.token_target) THEN
            PERFORM pg_advisory_xact_lock(hashtextextended(
                jsonb_build_array('cq-drain-token',q,r.tenant_id,r.token_jti)::text,0));
            IF (SELECT count(*) FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                 AND token_jti=r.token_jti AND token_place IS NOT NULL)>=g.token_target
            THEN RETURN 'token'; END IF;
        END IF;
        g.max_waiting:=g.waiting_target;
        g.tenant_max:=g.tenant_target;
        g.token_max:=g.token_target;
    END IF;
    arrival := nextval('cq_arrival');
    -- A fresh snapshot after the try-lock catches a just-committed holder.
    FOR i IN 0..g.token_max-1 LOOP
        tok := 1+(arrival+i)%g.token_max;
        IF NOT EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
               AND token_jti=r.token_jti AND token_place=tok) THEN
            IF pg_try_advisory_xact_lock(hashtextextended(
                jsonb_build_array('cq-token',q,r.tenant_id,r.token_jti,tok)::text,0)) THEN
                IF NOT EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                    AND token_jti=r.token_jti AND token_place=tok) THEN EXIT; END IF;
            END IF;
        END IF;
        tok := NULL;
    END LOOP;
    IF tok IS NULL THEN RETURN 'token'; END IF;
    FOR i IN 0..g.tenant_max-1 LOOP
        seat := 1+(arrival+i)%g.tenant_max;
        IF NOT EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
             AND tenant_place=seat) THEN
            IF pg_try_advisory_xact_lock(hashtextextended(
                jsonb_build_array('cq-tenant',q,r.tenant_id,seat)::text,0)) THEN
                IF NOT EXISTS (SELECT FROM cq_run WHERE queue_id=q AND tenant_id=r.tenant_id
                    AND tenant_place=seat) THEN EXIT; END IF;
            END IF;
        END IF;
        seat := NULL;
    END LOOP;
    IF seat IS NULL THEN RETURN 'tenant'; END IF;
    start_at := 1+arrival%g.max_waiting;
    SELECT place INTO pos FROM cq_place WHERE queue_id=q AND NOT occupied AND place<=g.max_waiting AND place>=start_at
        ORDER BY place LIMIT 1 FOR UPDATE SKIP LOCKED;
    IF NOT FOUND THEN
        SELECT place INTO pos FROM cq_place WHERE queue_id=q AND NOT occupied AND place<=g.max_waiting AND place<start_at
            ORDER BY place LIMIT 1 FOR UPDATE SKIP LOCKED;
    END IF;
    IF NOT FOUND THEN RETURN 'queue'; END IF;
    at_time := clock_timestamp();
    IF r.expire_at<=at_time THEN RETURN 'expired'; END IF;
    until_at := at_time+least(g.wait_ms,budget_ms)*interval '1 millisecond';
    UPDATE cq_place SET occupied=true WHERE queue_id=q AND place=pos;
    UPDATE cq_run SET state='waiting',seq=arrival,place=pos,tenant_place=seat,token_place=tok,
        profile=kind,table_bytes=bytes_len,queued_at=at_time,wait_end=until_at,expire_at=until_at
     WHERE invocation_id=inv;
    IF ready AND NOT cq_source_ready_v2(q,me,inv) THEN RETURN 'expired'; END IF;
    RETURN 'waiting';
END;
$$;

REVOKE EXECUTE ON FUNCTION cq_live_servers_v3(BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_resize_v3(BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_enqueue_v3(BIGINT,BIGINT,UUID,TEXT,TEXT,BIGINT,BOOLEAN,INTEGER) FROM PUBLIC;
