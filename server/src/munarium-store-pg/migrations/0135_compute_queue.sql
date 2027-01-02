-- SPDX-License-Identifier: Apache-2.0
-- Code Mode v2. An installation starts with no enabled queues. Server holds
-- the caller and the content. The store arbitrates eligibility and ownership.
-- Functions run with the caller's table privileges. Never replace a function
-- used by an older Server during a rolling change.
CREATE TABLE cq_queue (
    queue_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    environment_id TEXT NOT NULL CHECK (environment_id <> ''),
    queue_name TEXT NOT NULL CHECK (queue_name <> ''),
    UNIQUE (environment_id, queue_name),
    UNIQUE (environment_id, queue_id)
);

CREATE TABLE cq_route (
    environment_id TEXT NOT NULL,
    tenant_id TEXT NOT NULL,
    queue_id BIGINT NOT NULL,
    PRIMARY KEY (environment_id, tenant_id),
    FOREIGN KEY (environment_id, queue_id) REFERENCES cq_queue(environment_id, queue_id),
    UNIQUE (queue_id, tenant_id)
);

CREATE TABLE cq_gate (
    queue_id BIGINT PRIMARY KEY REFERENCES cq_queue,
    enabled BOOLEAN NOT NULL DEFAULT false,
    policy_epoch BIGINT NOT NULL DEFAULT 1 CHECK (policy_epoch > 0),
    max_waiting INTEGER NOT NULL CHECK (max_waiting > 0),
    tenant_max INTEGER NOT NULL CHECK (tenant_max > 0),
    token_max INTEGER NOT NULL DEFAULT 1 CHECK (token_max BETWEEN 1 AND tenant_max),
    wait_ms INTEGER NOT NULL DEFAULT 30000 CHECK (wait_ms > 0),
    CHECK (tenant_max <= max_waiting)
);

CREATE SEQUENCE cq_arrival;

-- A rotating allocation splits enqueues over the free places. Reservations
-- retain their places until seal. The places are reusable on transaction end.
CREATE TABLE cq_place (
    queue_id BIGINT NOT NULL REFERENCES cq_queue,
    place INTEGER NOT NULL CHECK (place>0),
    occupied BOOLEAN NOT NULL DEFAULT false,
    PRIMARY KEY (queue_id,place)
);
CREATE INDEX cq_free ON cq_place(queue_id,place) WHERE NOT occupied;

CREATE TABLE cq_progress (
    queue_id BIGINT PRIMARY KEY REFERENCES cq_queue,
    highest BIGINT NOT NULL DEFAULT 0,
    full_at TIMESTAMPTZ NOT NULL DEFAULT '-infinity',
    advanced_at TIMESTAMPTZ NOT NULL DEFAULT '-infinity'
);

CREATE FUNCTION cq_grow_v2() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF TG_OP='INSERT' THEN
        INSERT INTO cq_progress(queue_id) VALUES (NEW.queue_id);
    ELSIF NEW.max_waiting<OLD.max_waiting OR NEW.token_max<OLD.token_max OR NEW.tenant_max<OLD.tenant_max THEN
        IF NEW.enabled OR OLD.enabled OR EXISTS (SELECT FROM cq_run WHERE queue_id=NEW.queue_id)
        THEN RAISE EXCEPTION 'drain queue before decreasing limits'; END IF;
        DELETE FROM cq_place WHERE queue_id=NEW.queue_id AND place>NEW.max_waiting;
    END IF;
    INSERT INTO cq_place(queue_id,place)
     SELECT NEW.queue_id,number FROM generate_series(
       CASE WHEN TG_OP='INSERT' THEN 1 ELSE OLD.max_waiting::bigint+1 END,NEW.max_waiting) number;
    RETURN NEW;
END;
$$;
CREATE TRIGGER cq_grow AFTER INSERT OR UPDATE ON cq_gate
 FOR EACH ROW EXECUTE FUNCTION cq_grow_v2();

CREATE TABLE cq_owner (
    queue_id BIGINT NOT NULL REFERENCES cq_queue,
    owner UUID NOT NULL,
    alive_until TIMESTAMPTZ NOT NULL,
    dead_at TIMESTAMPTZ,
    PRIMARY KEY (queue_id, owner)
);

CREATE TABLE cq_worker (
    queue_id BIGINT NOT NULL REFERENCES cq_queue,
    worker UUID NOT NULL,
    spent BIGINT NOT NULL DEFAULT 0 CHECK (spent >= 0),
    alive_until TIMESTAMPTZ NOT NULL,
    large_capable BOOLEAN NOT NULL,
    PRIMARY KEY (queue_id, worker)
);

CREATE TABLE cq_tenant (
    queue_id BIGINT NOT NULL,
    tenant_id TEXT NOT NULL,
    PRIMARY KEY (queue_id, tenant_id),
    FOREIGN KEY (queue_id, tenant_id) REFERENCES cq_route(queue_id, tenant_id) ON DELETE CASCADE
);

CREATE TABLE cq_run (
    invocation_id TEXT PRIMARY KEY REFERENCES mcp_invocations,
    queue_id BIGINT NOT NULL,
    tenant_id TEXT NOT NULL,
    token_jti TEXT NOT NULL CHECK (token_jti <> ''),
    owner UUID NOT NULL,
    evidence_id TEXT NOT NULL,
    artifact_hash TEXT NOT NULL,
    program_sha256 TEXT NOT NULL,
    program_bytes BIGINT NOT NULL CHECK (program_bytes BETWEEN 1 AND 8192),
    table_bytes BIGINT,
    profile TEXT CHECK (profile IN ('standard', 'large')),
    source_ready BOOLEAN NOT NULL DEFAULT false,
    state TEXT NOT NULL CHECK (state IN ('preparing','waiting','claimed','sealed','cleanup')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    seq BIGINT,
    place INTEGER,
    tenant_place INTEGER,
    token_place INTEGER,
    fair_round BIGINT,
    eligible_at TIMESTAMPTZ NOT NULL DEFAULT '-infinity',
    misses INTEGER NOT NULL DEFAULT 0 CHECK (misses BETWEEN 0 AND 4),
    queued_at TIMESTAMPTZ,
    wait_end TIMESTAMPTZ,
    gen BIGINT NOT NULL DEFAULT 0 CHECK (gen >= 0),
    worker UUID,
    ticket BIGINT CHECK (ticket > 0),
    claim_end TIMESTAMPTZ,
    run_end TIMESTAMPTZ,
    expire_at TIMESTAMPTZ NOT NULL,
    FOREIGN KEY (queue_id, tenant_id) REFERENCES cq_route(queue_id, tenant_id),
    FOREIGN KEY (queue_id, owner) REFERENCES cq_owner,
    FOREIGN KEY (queue_id, worker) REFERENCES cq_worker,
    CHECK ((place IS NOT NULL) = (state IN ('waiting','claimed'))),
    CHECK ((tenant_place IS NOT NULL) = (place IS NOT NULL)),
    CHECK ((token_place IS NOT NULL) = (state<>'preparing')),
    CHECK ((fair_round IS NOT NULL) = source_ready),
    CHECK (state = 'preparing' OR
           (seq IS NOT NULL AND queued_at IS NOT NULL AND wait_end IS NOT NULL
            AND profile IS NOT NULL AND table_bytes IS NOT NULL
            AND table_bytes BETWEEN 0 AND CASE profile WHEN 'large' THEN 268435456 ELSE 33554432 END)),
    CHECK (CASE WHEN state IN ('claimed','sealed','cleanup')
           THEN worker IS NOT NULL AND ticket IS NOT NULL AND claim_end IS NOT NULL AND source_ready
           ELSE worker IS NULL AND ticket IS NULL AND claim_end IS NULL END),
    CHECK ((state IN ('sealed','cleanup')) = (run_end IS NOT NULL))
);

CREATE UNIQUE INDEX cq_at ON cq_run(queue_id,place) WHERE place IS NOT NULL;
CREATE UNIQUE INDEX cq_share ON cq_run(queue_id,tenant_id,tenant_place) WHERE tenant_place IS NOT NULL;
CREATE UNIQUE INDEX cq_active ON cq_run(queue_id,tenant_id,token_jti,token_place) WHERE token_place IS NOT NULL;
CREATE INDEX cq_by_tenant ON cq_run(queue_id,tenant_id,fair_round DESC) WHERE fair_round IS NOT NULL;
CREATE INDEX cq_ready ON cq_run(queue_id,fair_round,seq) WHERE state='waiting' AND source_ready;
CREATE INDEX cq_ready_profile ON cq_run(queue_id,profile,fair_round,seq) WHERE state='waiting' AND source_ready;
CREATE INDEX cq_ready_owner ON cq_run(queue_id,owner,profile,fair_round,seq) WHERE state='waiting' AND source_ready;
CREATE INDEX cq_expiring ON cq_run(queue_id,expire_at);
CREATE INDEX cq_pending ON cq_run(queue_id,worker) WHERE state='claimed';
CREATE UNIQUE INDEX cq_ticket ON cq_run(queue_id,worker,ticket) WHERE ticket IS NOT NULL;
CREATE INDEX mcp_compute_completions_tenant_time
    ON mcp_compute_completions(tenant_id,completed_at,invocation_id);

CREATE TABLE cq_drain (
    queue_id BIGINT NOT NULL,
    invocation_id TEXT NOT NULL REFERENCES cq_run ON DELETE CASCADE,
    worker UUID NOT NULL,
    permit BIGINT NOT NULL,
    UNIQUE (queue_id,permit),
    until_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (queue_id, invocation_id),
    UNIQUE (queue_id, worker),
    FOREIGN KEY (queue_id, worker) REFERENCES cq_worker
);

-- Route registration and creation of another queue must be serialized.
-- A sharing lock only on a first route avoids blocking normal admissions.
CREATE FUNCTION cq_prepare_v2(q BIGINT, me UUID, inv TEXT, evidence TEXT,
    artifact TEXT, program_hash TEXT, size_bytes BIGINT, remaining_ms INTEGER)
RETURNS void LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    environment TEXT;
    tenant TEXT;
    jti TEXT;
BEGIN
    SELECT environment_id INTO STRICT environment FROM cq_queue WHERE queue_id=q;
    SELECT tenant_id,token_jti INTO STRICT tenant,jti FROM mcp_invocations
     WHERE invocation_id=inv AND tool='compute_evidence' AND form='compute_run'
       AND outcome IS NULL;
    IF remaining_ms IS NULL OR remaining_ms<=0 OR NOT EXISTS (
        SELECT 1 FROM cq_owner WHERE queue_id=q AND owner=me AND dead_at IS NULL
    ) THEN RAISE EXCEPTION 'inactive compute admission'; END IF;

    IF NOT EXISTS (SELECT 1 FROM cq_route WHERE environment_id=environment AND tenant_id=tenant) THEN
        LOCK TABLE cq_queue IN SHARE MODE;
        IF (SELECT count(*) FROM cq_queue WHERE environment_id=environment)=1 THEN
            INSERT INTO cq_route(environment_id,tenant_id,queue_id)
            VALUES (environment,tenant,q) ON CONFLICT DO NOTHING;
        END IF;
    END IF;
    PERFORM 1 FROM cq_route WHERE queue_id=q AND tenant_id=tenant FOR SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'compute route unavailable'; END IF;
    INSERT INTO cq_run(invocation_id,queue_id,tenant_id,token_jti,owner,evidence_id,
        artifact_hash,program_sha256,program_bytes,state,expire_at)
    VALUES (inv,q,tenant,jti,me,evidence,artifact,program_hash,size_bytes,'preparing',
            clock_timestamp()+remaining_ms*interval '1 millisecond');
END;
$$;

-- Assign one round on readiness. The second statement after the tenant
-- lock sees the previous holder's commit in READ COMMITTED.
CREATE FUNCTION cq_source_ready_v2(q BIGINT, me UUID, inv TEXT)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    tenant TEXT;
    turn BIGINT;
BEGIN
    SELECT tenant_id INTO tenant FROM cq_run WHERE invocation_id=inv AND queue_id=q
        AND owner=me AND state='waiting' AND NOT source_ready FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO cq_tenant(queue_id,tenant_id) VALUES (q,tenant) ON CONFLICT DO NOTHING;
    PERFORM 1 FROM cq_tenant WHERE queue_id=q AND tenant_id=tenant FOR UPDATE;
    SELECT 1+greatest(p.highest,(SELECT max(fair_round) FROM cq_run
        WHERE queue_id=q AND tenant_id=tenant AND fair_round IS NOT NULL))
        INTO STRICT turn FROM cq_progress p WHERE p.queue_id=q;
    UPDATE cq_run SET source_ready=true,fair_round=turn WHERE invocation_id=inv
        AND wait_end>clock_timestamp() AND EXISTS (SELECT FROM cq_gate WHERE queue_id=q AND enabled);
    RETURN FOUND;
END;
$$;

-- No lane, session counter or common row lock. A transaction-local lock
-- on the candidate place avoids joining a queue behind a concurrent insert.
-- The unique indexes remain the final check.
CREATE FUNCTION cq_enqueue_v2(q BIGINT, epoch BIGINT, me UUID, inv TEXT,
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
    SELECT * INTO g FROM cq_gate WHERE queue_id=q AND enabled AND policy_epoch=epoch;
    IF NOT FOUND THEN RETURN 'disabled'; END IF;
    SELECT * INTO r FROM cq_run WHERE queue_id=q AND invocation_id=inv
        AND owner=me AND state='preparing' FOR UPDATE;
    IF NOT FOUND OR NOT EXISTS (SELECT FROM cq_owner WHERE queue_id=q
        AND owner=me AND dead_at IS NULL) THEN RETURN 'stale'; END IF;
    IF budget_ms IS NULL OR budget_ms<=0 OR r.expire_at<=clock_timestamp()
       THEN RETURN 'expired'; END IF;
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
    SELECT place INTO pos FROM cq_place WHERE queue_id=q AND NOT occupied AND place>=start_at
        ORDER BY place LIMIT 1 FOR UPDATE SKIP LOCKED;
    IF NOT FOUND THEN
        SELECT place INTO pos FROM cq_place WHERE queue_id=q AND NOT occupied AND place<start_at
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

-- Release exactly once, including cancellation, expiry and owner loss.
CREATE FUNCTION cq_release_v2() RETURNS trigger LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    IF OLD.place IS NOT NULL AND (TG_OP='DELETE' OR NEW.place IS NULL) THEN
        UPDATE cq_place SET occupied=false WHERE queue_id=OLD.queue_id AND place=OLD.place AND occupied;
        IF NOT FOUND THEN RAISE EXCEPTION 'missing queue place'; END IF;
    END IF;
    RETURN NULL;
END;
$$;
CREATE TRIGGER cq_release AFTER DELETE OR UPDATE OF place ON cq_run
 FOR EACH ROW EXECUTE FUNCTION cq_release_v2();

-- A peer may reserve but never send on another owner's behalf. The worker
-- picks exactly one lookup peer. Do not lock the owner after the worker.
CREATE FUNCTION cq_reserve_v2(q BIGINT, epoch BIGINT, me UUID, boot UUID,
    offer BIGINT, connected UUID[], fits TEXT[], max_unsealed BIGINT)
RETURNS TABLE (decision TEXT, selected UUID)
LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
    w cq_worker%ROWTYPE;
    at_time TIMESTAMPTZ;
    p cq_progress%ROWTYPE;
    full_set BOOLEAN;
BEGIN
    decision := 'stale';
    IF max_unsealed IS NULL OR max_unsealed<1 OR offer IS NULL OR offer<1
       OR (me=ANY(connected)) IS NOT TRUE
       OR NOT EXISTS (SELECT FROM cq_gate WHERE queue_id=q AND enabled AND policy_epoch=epoch)
       OR NOT EXISTS (SELECT FROM cq_owner WHERE queue_id=q AND owner=me AND dead_at IS NULL)
    THEN RETURN NEXT; RETURN; END IF;
    -- Serialize tickets but allow the foreign key check of a concurrent drain.
    SELECT * INTO w FROM cq_worker WHERE queue_id=q AND worker=boot FOR NO KEY UPDATE;
    IF NOT FOUND OR w.spent>=offer OR w.alive_until<=clock_timestamp()
    THEN RETURN NEXT; RETURN; END IF;
    UPDATE cq_worker SET spent=offer WHERE queue_id=q AND worker=boot;
    IF (SELECT count(*) FROM cq_run WHERE queue_id=q AND worker=boot AND state='claimed')>=max_unsealed
    THEN decision := 'limited'; RETURN NEXT; RETURN; END IF;
    at_time := clock_timestamp();
    SELECT rr.* INTO r FROM cq_run rr
      WHERE rr.queue_id=q AND rr.state='waiting' AND rr.source_ready
        AND rr.eligible_at<=at_time AND rr.wait_end>at_time
        AND rr.owner=ANY(connected) AND rr.profile=ANY(fits)
        AND (rr.profile='standard' OR w.large_capable)
        AND EXISTS (SELECT FROM cq_owner o WHERE o.queue_id=q AND o.owner=rr.owner AND o.dead_at IS NULL)
      ORDER BY rr.fair_round,rr.seq LIMIT 1 FOR UPDATE OF rr SKIP LOCKED;
    IF NOT FOUND OR r.wait_end<=clock_timestamp() THEN decision := 'empty'; RETURN NEXT; RETURN; END IF;
    UPDATE cq_run SET state='claimed',gen=gen+1,worker=boot,ticket=offer,
        claim_end=least(wait_end,at_time+interval '2 seconds'),
        expire_at=least(wait_end,at_time+interval '2 seconds') WHERE invocation_id=r.invocation_id;
    DELETE FROM cq_drain WHERE invocation_id=r.invocation_id;
    SELECT * INTO p FROM cq_progress WHERE queue_id=q AND advanced_at<=at_time-interval '100 milliseconds'
        FOR UPDATE SKIP LOCKED;
    IF FOUND THEN
        full_set := NOT EXISTS (SELECT FROM cq_owner WHERE queue_id=q AND dead_at IS NULL
                                AND (owner=ANY(connected)) IS NOT TRUE);
        UPDATE cq_progress SET advanced_at=at_time,full_at=CASE WHEN full_set THEN at_time ELSE full_at END,
            highest=CASE WHEN full_set OR p.full_at<at_time-interval '1 second'
                THEN greatest(highest,r.fair_round) ELSE highest END WHERE queue_id=q;
    END IF;
    decision := 'reserved';
    selected := r.owner;
    RETURN NEXT;
END;
$$;

-- Only the authenticated owner holding the invocation may use this result.
CREATE FUNCTION cq_claim_v2(q BIGINT, me UUID, boot UUID, offer BIGINT)
RETURNS TABLE (inv TEXT, generation BIGINT, until_at TIMESTAMPTZ)
LANGUAGE sql STABLE SET search_path FROM CURRENT AS $$
    SELECT invocation_id,gen,claim_end FROM cq_run
     WHERE queue_id=q AND owner=me AND worker=boot AND ticket=offer AND state='claimed'
       AND claim_end>clock_timestamp()
$$;

-- Called after giving up the Bind, or after claim expiry by a survivor.
-- A stale caller cannot undo a newer claim or an irreversible seal.
CREATE FUNCTION cq_return_v2(q BIGINT, inv TEXT, me UUID, n BIGINT, boot UUID,
    offer BIGINT, abandoned BOOLEAN)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
BEGIN
    UPDATE cq_run r SET state='waiting',gen=gen+1,worker=NULL,ticket=NULL,
        claim_end=NULL,expire_at=wait_end,
        eligible_at=clock_timestamp()+interval '250 milliseconds'*(1<<least(misses,3)),
        misses=least(4,misses+1)
     WHERE r.queue_id=q AND invocation_id=inv AND r.owner=me AND state='claimed'
       AND r.gen=n AND r.worker=boot AND ticket=offer AND wait_end>clock_timestamp()
       AND (abandoned OR claim_end<=clock_timestamp())
       AND EXISTS (SELECT 1 FROM cq_owner o WHERE o.queue_id=q AND o.owner=r.owner
                   AND o.dead_at IS NULL);
    RETURN FOUND;
END;
$$;

-- Volunteer only while the worker could fit a large job after cleanup.
-- The same worker may refresh its intent, but no worker owns the job yet.
CREATE FUNCTION cq_drain_v2(q BIGINT, boot UUID, connected UUID[])
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    at_time TIMESTAMPTZ;
    capable BIGINT;
    chosen TEXT;
    slot BIGINT;
    until_at TIMESTAMPTZ;
BEGIN
    PERFORM 1 FROM cq_gate WHERE queue_id=q AND enabled;
    IF NOT FOUND THEN RETURN false; END IF;
    at_time := clock_timestamp();
    DELETE FROM cq_drain WHERE queue_id=q AND worker=boot;
    DELETE FROM cq_drain WHERE queue_id=q AND invocation_id IN (
        SELECT d.invocation_id FROM cq_drain d
         WHERE d.queue_id=q AND d.worker<>boot AND d.until_at<=at_time
         FOR UPDATE SKIP LOCKED
    );
    IF NOT EXISTS (SELECT 1 FROM cq_worker WHERE queue_id=q AND worker=boot
            AND large_capable AND alive_until>at_time) THEN RETURN false; END IF;
    SELECT count(*) INTO capable FROM cq_worker WHERE queue_id=q AND large_capable
        AND alive_until>at_time;
    SELECT s INTO slot FROM generate_series(1,(capable+1)/2) s
        WHERE NOT EXISTS (SELECT FROM cq_drain WHERE queue_id=q AND permit=s)
        ORDER BY s LIMIT 1;
    IF NOT FOUND THEN RETURN false; END IF;
    SELECT r.invocation_id,least(r.wait_end,at_time+interval '1500 milliseconds')
      INTO chosen,until_at FROM cq_run r
      JOIN cq_owner o ON o.queue_id=r.queue_id AND o.owner=r.owner
     WHERE r.queue_id=q AND r.state='waiting' AND r.source_ready AND r.profile='large'
       AND r.eligible_at<=at_time AND r.queued_at<=at_time-interval '1 second' AND r.wait_end>at_time
       AND r.owner=ANY(connected) AND o.dead_at IS NULL
       AND NOT EXISTS (SELECT 1 FROM cq_drain d WHERE d.queue_id=q AND d.invocation_id=r.invocation_id)
     ORDER BY r.fair_round,r.seq LIMIT 1 FOR UPDATE OF r SKIP LOCKED;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO cq_drain VALUES (q,chosen,boot,slot,until_at) ON CONFLICT DO NOTHING;
    RETURN FOUND;
END;
$$;

-- Executed only by the owner inside its locked authorization transaction.
-- The caller already locked the run, evidence and authority. Zero rows
-- means rollback. A lost COMMIT acknowledgement never permits an Open.
CREATE FUNCTION cq_seal_v2(q BIGINT, inv TEXT, me UUID, n BIGINT,
    boot UUID, offer BIGINT, ready_left_ms INTEGER)
RETURNS TIMESTAMPTZ LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
    at_time TIMESTAMPTZ;
    deadline TIMESTAMPTZ;
BEGIN
    SELECT * INTO r FROM cq_run WHERE queue_id=q AND invocation_id=inv AND owner=me
       AND gen=n AND worker=boot AND ticket=offer AND state='claimed' FOR UPDATE;
    IF NOT FOUND THEN RETURN NULL; END IF;
    PERFORM 1 FROM cq_owner WHERE queue_id=q AND owner=me AND dead_at IS NULL FOR SHARE;
    IF NOT FOUND THEN RETURN NULL; END IF;
    at_time := clock_timestamp();
    IF ready_left_ms IS NULL OR ready_left_ms NOT BETWEEN 201 AND 1000
       OR r.wait_end<=at_time
       OR NOT EXISTS (SELECT 1 FROM cq_gate WHERE queue_id=q AND enabled)
    THEN RETURN NULL; END IF;
    deadline := at_time+CASE r.profile WHEN 'large' THEN interval '45 seconds'
                                      ELSE interval '15 seconds' END;
    UPDATE cq_run SET state='sealed',place=NULL,tenant_place=NULL,run_end=deadline,expire_at=deadline
     WHERE invocation_id=inv;
    RETURN deadline;
END;
$$;

-- Call after Completion::save in the same transaction with the run row
-- already locked. An error rolls back the completion too. No reaping from
-- a heartbeat alone once sent. Acknowledged cleanup and timeout are distinct.
CREATE FUNCTION cq_finish_v2(q BIGINT, inv TEXT, me UUID, n BIGINT, expected TEXT,
    boot UUID, offer BIGINT, uncertain BOOLEAN)
RETURNS void LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
BEGIN
    SELECT * INTO STRICT r FROM cq_run WHERE queue_id=q AND invocation_id=inv
       AND owner=me AND gen=n AND state=expected AND state<>'cleanup'
       AND worker IS NOT DISTINCT FROM boot AND ticket IS NOT DISTINCT FROM offer FOR UPDATE;
    IF NOT EXISTS (SELECT 1 FROM mcp_compute_completions c JOIN mcp_invocations i
                       USING (invocation_id,tenant_id)
                    WHERE c.invocation_id=inv AND c.tenant_id=r.tenant_id AND i.outcome IS NOT NULL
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

-- Reapers identify abandoned pre-dispatch work and expired runs, never
-- start a program. The caller supplies the generation from its bounded scan.
CREATE FUNCTION cq_reap_v2(q BIGINT, inv TEXT, n BIGINT)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
    at_time TIMESTAMPTZ;
    sent BOOLEAN;
BEGIN
    SELECT * INTO r FROM cq_run WHERE queue_id=q AND invocation_id=inv AND gen=n FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;
    at_time := clock_timestamp();
    IF r.state='cleanup' THEN
        IF r.expire_at>at_time THEN RETURN false; END IF;
        DELETE FROM cq_run WHERE invocation_id=inv;
        RETURN true;
    END IF;
    sent := r.state='sealed';
    IF sent THEN
        IF r.run_end>at_time THEN RETURN false; END IF;
    ELSIF r.expire_at>at_time OR (r.state='claimed' AND r.wait_end>at_time) THEN
        IF NOT EXISTS (SELECT 1 FROM cq_owner WHERE queue_id=q AND owner=r.owner AND dead_at IS NOT NULL)
        THEN RETURN false; END IF;
    END IF;
    UPDATE mcp_invocations SET outcome=CASE WHEN sent THEN 'withheld' ELSE 'refused' END,
        outcome_status=503,outcome_at=at_time
     WHERE invocation_id=inv AND tenant_id=r.tenant_id AND outcome IS NULL;
    IF NOT FOUND THEN
        -- A terminal invocation must not strand other runs in this batch.
        -- Preserve its outcome and hold a sealed child's token through cleanup.
        RAISE WARNING 'compute invocation already finished: %', inv;
        IF sent THEN
            UPDATE cq_run SET state='cleanup',expire_at=run_end+interval '2 seconds'
             WHERE invocation_id=inv;
        ELSE
            DELETE FROM cq_run WHERE invocation_id=inv;
        END IF;
        RETURN true;
    END IF;
    INSERT INTO mcp_compute_completions(invocation_id,tenant_id,evidence_id,artifact_hash,
            program_sha256,elapsed_ms,outcome)
    VALUES (inv,r.tenant_id,r.evidence_id,r.artifact_hash,r.program_sha256,
            greatest(0,(extract(epoch FROM (at_time-r.created_at))*1000)::bigint),
            CASE WHEN sent THEN 'withheld' ELSE 'refused' END);
    PERFORM cq_finish_v2(q,inv,r.owner,n,r.state,r.worker,r.ticket,sent);
    RETURN true;
END;
$$;

-- Do not hold a worker lock during recovery. Death of the owner is not
-- evidence that a sealed child has stopped.
CREATE FUNCTION cq_recover_v2(q BIGINT, batch_size INTEGER)
RETURNS INTEGER LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
DECLARE
    r cq_run%ROWTYPE;
    changed INTEGER := 0;
    at_time TIMESTAMPTZ := clock_timestamp();
BEGIN
    IF batch_size IS NULL OR batch_size<1 THEN RAISE EXCEPTION 'invalid recovery batch'; END IF;
    FOR r IN SELECT rr.* FROM cq_run rr JOIN cq_owner o USING(queue_id,owner)
        WHERE rr.queue_id=q AND (rr.expire_at<=at_time OR
            (o.dead_at IS NOT NULL AND rr.state NOT IN ('sealed','cleanup')))
        ORDER BY rr.expire_at,rr.invocation_id LIMIT batch_size FOR UPDATE OF rr SKIP LOCKED
    LOOP
        IF r.state='claimed' AND cq_return_v2(q,r.invocation_id,r.owner,r.gen,r.worker,r.ticket,false)
        THEN changed := changed+1;
        ELSIF cq_reap_v2(q,r.invocation_id,r.gen) THEN changed := changed+1;
        END IF;
    END LOOP;
    RETURN changed;
END;
$$;

-- Exclude dead owners only on a separate healthy observer's decision.
-- A late renewal can win until that decision. It cannot undo one.
CREATE FUNCTION cq_heartbeat_v2(q BIGINT, me UUID)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
BEGIN
    UPDATE cq_owner SET alive_until=clock_timestamp()+interval '3 seconds'
     WHERE queue_id=q AND owner=me AND dead_at IS NULL;
    RETURN FOUND;
END;
$$;

CREATE FUNCTION cq_mark_dead_v2(q BIGINT, candidate UUID)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
BEGIN
    PERFORM 1 FROM cq_owner WHERE queue_id=q AND owner=candidate FOR UPDATE;
    UPDATE cq_owner SET dead_at=clock_timestamp() WHERE queue_id=q AND owner=candidate
       AND dead_at IS NULL AND alive_until<=clock_timestamp();
    RETURN FOUND;
END;
$$;

CREATE FUNCTION cq_cleaned_v2(q BIGINT, boot UUID, offer BIGINT, n BIGINT)
RETURNS BOOLEAN LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
BEGIN
    DELETE FROM cq_run WHERE queue_id=q AND state='cleanup' AND worker=boot
        AND ticket=offer AND gen=n;
    RETURN FOUND;
END;
$$;

REVOKE EXECUTE ON FUNCTION cq_recover_v2(BIGINT,INTEGER) FROM PUBLIC;
-- Grant these explicitly to the Server role if migrations run as another role.
REVOKE EXECUTE ON FUNCTION cq_prepare_v2(BIGINT,UUID,TEXT,TEXT,TEXT,TEXT,BIGINT,INTEGER) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_enqueue_v2(BIGINT,BIGINT,UUID,TEXT,TEXT,BIGINT,BOOLEAN,INTEGER) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_source_ready_v2(BIGINT,UUID,TEXT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_reserve_v2(BIGINT,BIGINT,UUID,UUID,BIGINT,UUID[],TEXT[],BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_claim_v2(BIGINT,UUID,UUID,BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_return_v2(BIGINT,TEXT,UUID,BIGINT,UUID,BIGINT,BOOLEAN) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_drain_v2(BIGINT,UUID,UUID[]) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_seal_v2(BIGINT,TEXT,UUID,BIGINT,UUID,BIGINT,INTEGER) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_finish_v2(BIGINT,TEXT,UUID,BIGINT,TEXT,UUID,BIGINT,BOOLEAN) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_reap_v2(BIGINT,TEXT,BIGINT) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_heartbeat_v2(BIGINT,UUID) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_mark_dead_v2(BIGINT,UUID) FROM PUBLIC;
REVOKE EXECUTE ON FUNCTION cq_cleaned_v2(BIGINT,UUID,BIGINT,BIGINT) FROM PUBLIC;
