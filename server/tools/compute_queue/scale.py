# SPDX-License-Identifier: Apache-2.0
"""Open-loop offers and durable, prepared queue calls. No worker payloads."""

import asyncio
import json
import sys
from bisect import bisect_left
from collections import Counter, defaultdict
from contextlib import AsyncExitStack, contextmanager
from itertools import count
from multiprocessing import get_context
from statistics import median
from time import monotonic, process_time, sleep

import asyncpg

from cases import (
    CLAIM,
    CLEAN,
    ENQUEUE_NAME,
    FINISH,
    PREPARE,
    READY,
    RESERVE,
    SEAL,
    Failure,
    Trace,
    check,
)

# The claim and the diagnostic share a statement snapshot. Only an empty
# result reads the ticket again. In 0135 an uncapped claim_end is exactly
# the database's reservation timestamp plus two seconds.
OBSERVE_CLAIM = f"""
WITH attempted AS MATERIALIZED ({CLAIM}),
miss AS MATERIALIZED (
    SELECT clock_timestamp() AS observed WHERE NOT EXISTS (SELECT FROM attempted)
)
SELECT inv, generation, NULL::text AS lost_job, NULL::json AS diagnostic
FROM attempted
UNION ALL
SELECT NULL, r.gen, r.invocation_id, json_build_object(
    'state', r.state, 'row_owner', r.owner, 'asking_owner', $1::uuid,
    'worker', $2::uuid, 'ticket', $3::bigint,
    'uncapped', r.claim_end < r.wait_end,
    'since_reserve_statement_ms', extract(epoch FROM (miss.observed - $4::timestamptz)) * 1000,
    'past_end_ms', extract(epoch FROM (miss.observed - r.claim_end)) * 1000,
    'reserve_to_claim_ms', CASE WHEN r.claim_end < r.wait_end THEN
        extract(epoch FROM (miss.observed - r.claim_end + interval '2 seconds')) * 1000 END
)
FROM miss LEFT JOIN cq_run r ON r.queue_id=1 AND r.worker=$2 AND r.ticket=$3
""".strip()
RECOVER = "SELECT cq_return_v2(1,$1,$2,$3,$4,$5,false)"

STEPS = {
    "prepare": PREPARE,
    "enqueue": f"SELECT {ENQUEUE_NAME}(1,1,$1,$2,$3,2048,false,$4)",
    "ready": READY,
    "reserve": f"SELECT *, statement_timestamp() FROM ({RESERVE}) AS reservation",
    "claim": OBSERVE_CLAIM,
    "seal": SEAL,
    "finish": FINISH,
    "cleanup": CLEAN,
}


CALLS = {**STEPS, "recover": RECOVER}


def expired_claim(detail):
    return (
        detail["state"] == "claimed"
        and detail["selected_owner"] == detail["asking_owner"] == detail["row_owner"]
        and detail["uncapped"]
        and detail["past_end_ms"] >= 0
    )


def acceptable_losses(lost, completed):
    return lost == 0 or 1000 * lost < completed


def tenant(i, mix):
    if mix == "one":
        return "t0"
    if mix == "mixed":
        return "t0" if i % 2 == 0 else "t" + str(1 + (i // 2) % 15)
    return "t" + str(i % 16)


async def seed(args, db, members):
    # Seed by the real functions, outside both measurement and warm-up.
    await db.execute(f"""
        CREATE FUNCTION trial_seed(owners uuid[], tenants text[], unfit boolean)
        RETURNS void LANGUAGE plpgsql AS $$
        DECLARE
            job text;
            actor uuid;
        BEGIN
            FOR i IN 1..cardinality(tenants) LOOP
                job := 'seed-' || i;
                actor := owners[1+(i-1)%(cardinality(owners)-unfit::int)];
                IF unfit AND i BETWEEN 1001 AND 2000 THEN
                    actor := owners[cardinality(owners)];
                END IF;
                PERFORM trial_prepare(job,tenants[i],job,actor);
                IF {ENQUEUE_NAME}(1,1,actor,job,
                    CASE WHEN unfit AND i<=1000 THEN 'large' ELSE 'standard' END,
                    2048,true,{args.wait_ms})<>'waiting' THEN
                    RAISE EXCEPTION 'seed admission';
                END IF;
            END LOOP;
        END;
        $$;
    """)
    await db.fetchval(
        "SELECT trial_seed($1,$2,$3)",
        members,
        [tenant(i, args.tenants) for i in range(args.depth)],
        args.unfit,
    )
    await db.execute("ANALYZE cq_run")


async def stats(db, cpu):
    usage = await asyncio.to_thread(cpu)
    row = await db.fetchrow("""
        SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'0/0')::bigint AS wal,
            xact_commit,deadlocks FROM pg_stat_database WHERE datname=current_database()
    """)
    statements = await db.fetch("""
        SELECT query,calls,total_exec_time,blk_read_time,blk_write_time,
            shared_blks_hit,shared_blks_read,shared_blks_dirtied,wal_bytes
        FROM pg_stat_statements WHERE toplevel
          AND dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
    """)
    times = {}
    for name, sql in CALLS.items():
        rows = [r for r in statements if r["query"].startswith(sql.split("(")[0] + "(")]
        times[name] = [
            sum(r[k] for r in rows)
            for k in (
                "calls",
                "total_exec_time",
                "blk_read_time",
                "blk_write_time",
                "shared_blks_hit",
                "shared_blks_read",
                "shared_blks_dirtied",
                "wal_bytes",
            )
        ]
    return dict(row), times, usage, monotonic(), process_time()


def percentiles(samples, *, exact=False):
    if not samples:
        return {}
    data = sorted(samples)
    result = {}
    for p in (5, 50, 95, 99, 100):
        ms = data[(len(data) - 1) * p // 100] * 1000
        result[f"p{p}"] = ms if exact else round(ms, 3)
    return result


def fairness(completions, start, seconds, mix):
    if mix == "one":
        return {}
    # Sliding windows with 100 ms steps. Show the hot tenant separately.
    groups = [f"t{i}" for i in range(int(mix == "mixed"), 16)]
    windows = []
    counts = Counter()
    left = right = 0
    for tick in range(seconds * 10 - 19):
        low = start + tick / 10
        while right < len(completions) and completions[right][0] < low + 2:
            counts[completions[right][1]] += 1
            right += 1
        while left < right and completions[left][0] < low:
            counts[completions[left][1]] -= 1
            left += 1
        values = [counts[t] for t in groups]
        windows.append(max(values) - min(values))
    return {
        "two_second_windows": len(windows),
        "max_peer_count_spread": max(windows, default=None),
        "completions": dict(Counter(t for _, t in completions)),
    }


async def delay(seconds):
    # Windows event-loop timers can round 1 and 2 ms to the same clock tick.
    # Python 3.11+ sleep uses a high-resolution waitable timer on Windows.
    before = monotonic()
    if seconds > 0:
        await asyncio.to_thread(sleep, seconds)
    return monotonic() - before


async def wait_until(deadline):
    # Keep long waits cancellable, then use the high-resolution timer.
    await asyncio.sleep(max(0, deadline - monotonic() - 0.05))
    await delay(deadline - monotonic())


def valid_delay(ms, measured):
    return bool(measured) and measured["p5"] >= ms and measured["p50"] >= ms


def backlog(samples):
    # Compare disjoint windows. A single cycle crossing a sampling boundary
    # may change pending by one even when arrivals and service are balanced.
    width = min(30, len(samples) // 2)
    check(width >= 2, "insufficient backlog samples")
    first = median(row["pending"] for row in samples[:width])
    last = median(row["pending"] for row in samples[-width:])
    return {
        "window_seconds": width,
        "peak_sample": max(row["pending"] for row in samples),
        "first_median": first,
        "last_median": last,
        "growing": last > first + 1,
    }


class Worker:
    def __init__(self, boot):
        self.boot = boot
        self.tickets = count(1)
        self.reserve = asyncio.Lock()
        self.busy = self.peak = self.held = 0


def required_places(args, shares=1):
    # Little's law at the offered rate with 50% spare capacity. Round up.
    return (3 * args.offer_rate * args.expected_ms + 2000 * shares - 1) // (
        2000 * shares
    )


def pool_size(args):
    if args.mode != "scale":
        return args.workers
    return min(args.workers * args.places, max(32, args.workers))


async def drive_share(args, options, members, workers, rank, pipe):
    idle = args.mode == "idle"
    connected = members[:-1] if args.unfit else members
    owners = connected[rank :: args.processes]
    timeline = defaultdict(list)
    history = []
    losses = []

    def record(job, event):
        history.append((monotonic(), job, event))

    scheduled = asyncio.Queue(
        maxsize=(args.offer_rate * 30 + args.processes - 1) // args.processes
    )
    events = []
    latencies = defaultdict(list)
    issued = 0

    def occupancy():
        return {
            "free_places": slots - sum(w.busy for w in fleet),
            "unreserved_places": slots - sum(w.held for w in fleet),
        }

    async def offer():
        nonlocal issued
        for i in count(rank, args.processes):
            due = origin + i / args.offer_rate
            if due >= end:
                break
            await delay(due - monotonic())
            if monotonic() < end:
                if scheduled.full():
                    p95 = {
                        k: percentiles(latencies[k])["p95"]
                        for k in STEPS
                        if latencies[k]
                    }
                    slowest = max(p95, key=p95.get) if p95 else "no measured step"
                    pool = percentiles(latencies["pool_wait"]).get("p95")
                    turn = percentiles(latencies["ticket_wait"]).get("p95")
                    check(
                        False,
                        f"driver backlog exceeds 30 seconds, {occupancy()}, "
                        f"p95 ms slowest SQL {slowest} {p95.get(slowest)}, "
                        f"pool_wait {pool}, ticket_wait {turn}",
                    )
                timeline["issued"].append(monotonic())
                scheduled.put_nowait((i, due))
                issued += 1
            else:
                break

    fleet = [Worker(boot) for boot in workers]
    places = 1 if idle else args.places
    slots = len(fleet) * places
    # Keep the connection count bounded even for 128 workers. A prepared
    # connection is borrowed for one SQL statement, never during the delay.
    connections = len(range(rank, pool_size(args), args.processes))
    scripts = asyncio.Queue(maxsize=connections)
    claims = asyncio.Queue(maxsize=1)

    async def drive(worker):
        boot = worker.boot

        timings = {}

        async def call(name, *params):
            elapsed = await delay(args.delay_ms / 1000)
            queued = monotonic()
            pool = claims if name == "claim" else scripts
            prepared = await pool.get()
            try:
                before = monotonic()
                row = await prepared[name].fetchrow(*params)
            finally:
                pool.put_nowait(prepared)
            now = monotonic()
            if name in ("reserve", "claim"):
                timings[name] = {
                    "delay_ms": elapsed * 1000,
                    "pool_ms": (before - queued) * 1000,
                    "sql_ms": (now - before) * 1000,
                }
            if start <= now < end:
                queue = "claim_pool_wait" if name == "claim" else "pool_wait"
                latencies[queue].append(before - queued)
                latencies[name].append(now - before)
                latencies["added_delay"].append(elapsed)
            return row

        while True:
            item = await scheduled.get()
            if item is None:
                return
            timeline["busy"].append(monotonic())
            worker.busy += 1
            check(worker.busy <= places, "worker over capacity")
            worker.peak = max(worker.peak, worker.busy)
            i, due = item
            if start <= due < end:
                latencies["schedule_lag"].append(monotonic() - due)
            actor = owners[(i // args.processes) % len(owners)]
            job = "run-" + str(i)
            await call("prepare", job, tenant(i, args.tenants), job, actor)
            record(job, "admit")
            check(
                (await call("enqueue", actor, job, "standard", args.wait_ms))[0]
                == "waiting",
                "enqueue",
            )
            check((await call("ready", actor, job))[0], "readiness")
            while True:
                # cq_worker.spent rejects out-of-order tickets. Only reservation
                # is serial per worker. The SQL backlog guard is twice its places.
                waiting = monotonic()
                async with worker.reserve:
                    acquired = monotonic()
                    if start <= acquired < end:
                        latencies["ticket_wait"].append(acquired - waiting)
                    ticket = next(worker.tickets)
                    decision, owner, reserved_at = await call(
                        "reserve",
                        actor,
                        boot,
                        ticket,
                        connected,
                        ["standard"],
                        2 * places,
                    )
                check(decision == "reserved" and owner in connected, "reservation")
                timeline["held"].append(monotonic())
                worker.held += 1
                inv, gen, lost_job, raw = await call(
                    "claim", owner, boot, ticket, reserved_at
                )
                if inv is not None:
                    break
                observed = monotonic()
                detail = {
                    **json.loads(raw),
                    "selected_owner": str(owner),
                    "second": observed - start,
                    **timings,
                }
                # Preserve the observation even if this or another driver fails.
                print(json.dumps({"empty_claim": detail}), file=sys.stderr, flush=True)
                check(
                    expired_claim(detail) and lost_job is not None,
                    "unexpected empty claim",
                )
                losses.append((lost_job, detail))
                timeline["returned"].append(observed)
                worker.held -= 1
                # Cancel this ticket without sealing. Use the exact guarded
                # return used by cq_recover_v2, scoped to this generation so
                # another task's claim cannot be recovered behind its back.
                check(
                    (await call("recover", lost_job, owner, gen, boot, ticket))[0],
                    "expired claim recovery",
                )
                # A new ticket picks an eligible head. Never repeat the admission.
            key = (inv, owner, gen, boot, ticket)
            check((await call("seal", *key, 900))[0], "seal")
            for event in ("seal", "send", "receive", "start"):
                record(inv, event)
            await call("finish", *key, "completed")
            record(inv, "release")
            check((await call("cleanup", boot, ticket, gen))[0], "cleanup")
            now = monotonic()
            worker.held -= 1
            worker.busy -= 1
            # Fairness follows the selected head, which may be a seeded job
            # from another tenant. Append in cleanup order without yielding.
            events.append((now, inv))
            if start <= now < end:
                latencies["cycle"].append(now - due)

    async with AsyncExitStack() as stack:
        for _ in range(connections):
            conn = await asyncpg.connect(**options)
            stack.push_async_callback(conn.close)
            scripts.put_nowait(
                {name: await conn.prepare(sql) for name, sql in CALLS.items()}
            )
        if not idle:
            conn = await asyncpg.connect(**options)
            stack.push_async_callback(conn.close)
            claims.put_nowait({"claim": await conn.prepare(OBSERVE_CLAIM)})
        pipe.send("ready")
        origin = pipe.recv()
        start = origin + args.warmup
        end = start + args.seconds
        await wait_until(origin)
        async with asyncio.TaskGroup() as group:
            if not idle:
                offers = group.create_task(offer())
                for _ in range(places):
                    for worker in fleet:
                        group.create_task(drive(worker))
            if idle:
                # Park each scripted worker after the one empty lookup.
                for boot in workers:
                    script = scripts.get_nowait()
                    decision, _, _ = await script["reserve"].fetchrow(
                        connected[0], boot, 1, connected, ["standard"], 2
                    )
                    check(decision == "empty", "idle lookup")
            await wait_until(start)
            late = monotonic() - start
            cpu0 = process_time()
            await wait_until(end)
            used = process_time() - cpu0
            lag = monotonic() - end
            if not idle:
                await offers
                for _ in range(slots):
                    await scheduled.put(None)
    check(all(w.busy == w.held == 0 for w in fleet), "place still occupied")
    check(issued == len(events), "missing cleanup")
    return {
        "timeline": timeline,
        "history": history,
        "losses": losses,
        "events": events,
        "latencies": latencies,
        "peaks": [w.peak for w in fleet],
        "cpu": used,
        "start_lag": late,
        "stop_lag": lag,
        "connections": connections + int(not idle),
    }


def child(pipe, *args):
    # Send only controlled diagnostics. Database credentials stay private.
    try:
        pipe.send(asyncio.run(drive_share(*args, pipe)))
    except (
        Failure,
        ExceptionGroup,
        asyncpg.PostgresError,
        OSError,
        TimeoutError,
    ) as exc:
        while isinstance(exc, BaseExceptionGroup):
            exc = exc.exceptions[0]
        pipe.send(str(exc) if isinstance(exc, Failure) else type(exc).__name__)
    finally:
        pipe.close()


@contextmanager
def drivers(args, options, members, workers):
    ctx = get_context("spawn")
    processes = []
    pipes = []
    try:
        for rank in range(args.processes):
            parent, remote = ctx.Pipe()
            pipes.append(parent)
            proc = ctx.Process(
                target=child,
                args=(
                    remote,
                    args,
                    options,
                    members,
                    workers[rank :: args.processes],
                    rank,
                ),
            )
            try:
                proc.start()
                processes.append(proc)
            finally:
                remote.close()
        yield pipes
        for proc in processes:
            proc.join(5)
            check(proc.exitcode == 0, "driver did not exit cleanly")
    finally:
        for proc in processes:
            if proc.is_alive():
                proc.terminate()
            proc.join()
            proc.close()
        for pipe in pipes:
            pipe.close()


async def receive(pipe, ready=False):
    result = await asyncio.to_thread(pipe.recv)
    if isinstance(result, str) and result != "ready":
        raise Failure(result)
    check((result == "ready") == ready, "unexpected driver message")
    return result


def combine(args, parts, stamps):
    # Replay raw timestamps in the system monotonic clock, including jobs
    # admitted on one process and selected by a worker on another.
    trace = Trace()
    labels = {}
    if args.mode != "idle":
        for i in range(args.depth):
            job = "seed-" + str(i + 1)
            labels[job] = tenant(i, args.tenants)
            trace.record(job, "admit")
    events = []
    history = []
    latencies = defaultdict(list)
    timeline = defaultdict(list)
    for rank, part in enumerate(parts):
        for index in range(len(part["events"])):
            i = rank + index * args.processes
            labels[f"run-{i}"] = tenant(i, args.tenants)
        events.extend(part["events"])
        history.extend(part["history"])
        for key, values in part["latencies"].items():
            latencies[key].extend(values)
        for key, values in part["timeline"].items():
            timeline[key].extend(values)
    for _, job, event in sorted(history, key=lambda row: row[0]):
        trace.record(job, event)
    events.sort(key=lambda row: row[0])
    completed_ids = {job for _, job in events}
    check(len(completed_ids) == len(events), "duplicate cleanup")
    expected = Counter(admit=len(labels))
    for event in ("seal", "send", "receive", "start", "release"):
        expected[event] = len(events)
    check(Counter(trace.counts()) == expected, "missing or extra events")
    check(all(trace.events[job, "admit"] == 1 for job in labels), "missing admission")
    check(
        all(trace.events[job, "release"] == 1 for job in completed_ids),
        "missing release",
    )
    timeline["done"] = [t for t, _ in events]
    for values in timeline.values():
        values.sort()

    def sample(t):
        issued, busy, held, done = (
            bisect_left(timeline[key], t) for key in ("issued", "busy", "held", "done")
        )
        slots = args.workers * args.places
        return {
            "pending": issued - done,
            "unsent": issued - busy,
            "free_places": slots - busy + done,
            "unreserved_places": slots
            - held
            + done
            + bisect_left(timeline["returned"], t),
            "done": done,
        }

    samples = [{"second": i, **sample(t)} for i, t in stamps]
    return labels, events, latencies, trace, samples, sample


async def sample_seconds(start, seconds, stamps):
    # Waiting on the database must not interrupt the driver's own clock.
    for i in range(seconds):
        await wait_until(start + i)
        now = monotonic()
        if start + i <= now < start + i + 1:
            stamps.append((i, now))


async def interrupt(start, pause):
    await wait_until(start + 45)
    return await asyncio.to_thread(pause)


def recovery(sample, start, end, times):
    before, frozen, resume, after = times
    baseline = median(sample(before - i)["pending"] for i in range(1, 31))
    elapsed = next(
        (
            i / 100
            for i in range(int((end - resume) * 100))
            if sample(resume + i / 100)["pending"] <= baseline
        ),
        None,
    )
    return {
        "pause_requested_at": before - start,
        "pause_confirmed_at": frozen - start,
        "resume_requested_at": resume - start,
        "resume_confirmed_at": after - start,
        "previous_median": baseline,
        "recovery_seconds": elapsed,
        "within_ten_seconds": elapsed is not None and elapsed <= 10,
    }


async def measure(args, db, options, members, workers, cpu, pause):
    idle = args.mode == "idle"
    if not idle:
        await seed(args, db, members)
    waits = Counter()
    stamps = []
    by_second = defaultdict(Counter)
    storage = {}
    async with AsyncExitStack() as stack:
        if args.snapshot:
            snapshot = await asyncpg.connect(**options)
            stack.push_async_callback(snapshot.close)
            await stack.enter_async_context(
                snapshot.transaction(isolation="repeatable_read", readonly=True)
            )
            await snapshot.fetchval("SELECT count(*) FROM cq_run")
        with drivers(args, options, members, workers) as pipes:
            async with asyncio.timeout(120):
                await asyncio.gather(*(receive(p, True) for p in pipes))
            origin = monotonic() + 0.5
            for pipe in pipes:
                pipe.send(origin)
            start = origin + args.warmup
            end = start + args.seconds
            await wait_until(start)
            start_lag = monotonic() - start
            host0 = process_time()
            interruption = None
            async with asyncio.TaskGroup() as observers:
                if not idle:
                    observers.create_task(sample_seconds(start, args.seconds, stamps))
                if args.pause:
                    interruption = observers.create_task(interrupt(start, pause))
                initial, steps0, cpu0, _, _ = await stats(db, cpu)
                while not idle and monotonic() < end:
                    for pipe in pipes:
                        if pipe.poll():
                            await receive(pipe)
                            raise Failure("driver ended early")
                    # Keep only fixed step and wait names. Never store query text.
                    values = await db.fetch("""
                        SELECT coalesce(wait_event_type,'active') AS kind,
                               coalesce(wait_event,'running') AS event,
                               CASE WHEN backend_type='autovacuum worker' THEN 'vacuum'
                                    WHEN query LIKE '%cq_reserve_v2(%' THEN 'reserve'
                                    WHEN query LIKE '%cq_enqueue_v3(%' THEN 'enqueue'
                                    WHEN query LIKE '%cq_source_ready_v2(%' THEN 'ready'
                                    WHEN query LIKE '%trial_finish(%' THEN 'finish'
                                    ELSE 'other' END AS step, count(*) AS n
                        FROM pg_stat_activity WHERE datname=current_database() AND state='active'
                        AND pid<>pg_backend_pid() GROUP BY 1,2,3
                    """)
                    second = int(monotonic() - start)
                    for row in values:
                        waits[row["kind"]] += row["n"]
                        by_second[second][row["step"] + "/" + row["event"]] += row["n"]
                    if second not in storage:
                        storage[second] = dict(
                            await db.fetchrow("""
                            SELECT checkpoints_timed + checkpoints_req AS checkpoints,
                                wal_write,wal_sync,wal_write_time,wal_sync_time,
                                (SELECT json_object_agg(relname,autovacuum_count)
                                 FROM pg_stat_user_tables WHERE relname IN
                                 ('cq_run','mcp_invocations','mcp_compute_completions'))::text AS vacuums
                            FROM pg_stat_bgwriter,pg_stat_wal
                        """)
                        )
                    await asyncio.sleep(min(0.1, max(0, end - monotonic())))
            await wait_until(end)
            lag = monotonic() - end
            host1 = process_time()
            final, steps1, cpu1, stamp, _ = await stats(db, cpu)
            parts = await asyncio.gather(*(receive(p) for p in pipes))

    labels, events, latencies, trace, samples, sample = combine(args, parts, stamps)
    pending0 = sample(start)["pending"]
    pending1 = sample(end)["pending"]
    issued = len(events)
    offered = pending1 - pending0 + sample(end)["done"] - sample(start)["done"]
    measured = [(t, labels[job]) for t, job in events if start <= t < end]
    durable = await db.fetch(
        "SELECT invocation_id,tenant_id FROM mcp_compute_completions WHERE outcome='completed'"
    )
    check(
        len(durable) == issued
        and {tuple(row) for row in durable}
        == {(job, labels[job]) for _, job in events},
        "durable completion identities",
    )
    remaining = await db.fetch("SELECT invocation_id,tenant_id FROM cq_run")
    check(
        {tuple(row) for row in remaining}
        == set(labels.items()) - {tuple(row) for row in durable},
        "missing or unexpected waiting jobs",
    )
    completed = len(measured)
    n = max(1, completed)
    db_use = (cpu1 - cpu0) / (args.cpus * args.seconds)
    cpu_seconds = [host1 - host0] + [part["cpu"] for part in parts]
    driver_use = [value / args.seconds for value in cpu_seconds]
    # Use the same unrounded observations for the lower bound and the receipt.
    latency_ms = {
        k: percentiles(v, exact=k == "added_delay") for k, v in latencies.items()
    }
    delays = [
        percentiles(part["latencies"]["added_delay"], exact=True) for part in parts
    ]
    statements = {}
    for stage in CALLS:
        calls, elapsed, reads, writes, hits, blocks, dirty, wal = [
            b - a for a, b in zip(steps0[stage], steps1[stage])
        ]
        statements[stage] = {
            "calls": calls,
            "execution_ms": round(elapsed, 3),
            "block_io_ms": round(reads + writes, 3),
            "shared_hits": hits,
            "shared_reads": blocks,
            "shared_dirtied": dirty,
            "wal_bytes": int(wal),
        }
    largest = max(statements, key=lambda k: statements[k]["execution_ms"])
    count = await db.fetchval(
        "SELECT count(*) FROM mcp_compute_completions WHERE outcome='completed'"
    )
    check(count == len(events) == issued, "durable completion count")
    check(
        await db.fetchval("SELECT count(*) FROM cq_run") == (0 if idle else args.depth),
        "queue depth",
    )
    rate = completed / args.seconds
    expired = await db.fetchval(
        "SELECT count(*) FROM cq_run WHERE wait_end <= clock_timestamp()"
    )
    trend = None if idle or len(samples) < 4 else backlog(samples)
    growing = bool(trend and trend["growing"])
    delay_ok = idle or (
        valid_delay(args.delay_ms, latency_ms.get("added_delay"))
        and all(valid_delay(args.delay_ms, d) for d in delays)
    )
    losses = [entry for part in parts for entry in part["losses"]]
    misses = [detail for _, detail in losses]
    measured_misses = sum(0 <= d["second"] < args.seconds for d in misses)
    completed_ids = {job for _, job in events}
    recovered = all(job in completed_ids for job, _ in losses)
    loss_ok = (
        recovered
        and acceptable_losses(len(losses), issued)
        and acceptable_losses(measured_misses, completed)
    )
    timing = {
        "lost_claim_budget": loss_ok,
        "delay_floor": delay_ok,
        "driver_cpu": max(driver_use) <= 0.7,
        "driver_boundaries": all(
            max(p["start_lag"], p["stop_lag"]) < 0.1 for p in parts
        ),
        "parent_boundaries": max(start_lag, lag) < 0.1,
        "sample_count": idle or len(samples) == args.seconds,
    }
    valid = all(timing.values())
    resource = "none observed"
    if not loss_ok:
        resource = "lost claims or unfinished recovery"
    elif not valid:
        resource = "invalid driver timing or CPU"
    elif db_use >= 0.95:
        resource = "database CPU"
    elif growing or (not idle and rate < args.rate):
        resource = "worker concurrency or delay"
        if waits and waits.most_common(1)[0][0] in ("Lock", "IO", "LWLock"):
            resource = "database " + waits.most_common(1)[0][0]
    if db_use > 0.5 and resource == "none observed":
        resource = "database CPU headroom below target"
    pause_result = (
        recovery(sample, start, end, interruption.result()) if interruption else None
    )
    criteria = {
        "no_deadlock": final["deadlocks"] == initial["deadlocks"],
        **timing,
        "target_rate": idle or rate >= args.rate,
        "stable_backlog": idle or not growing,
        "no_expiry": idle or not expired,
        "database_cpu": idle or db_use <= 0.5,
    }
    if pause_result:
        criteria["pause_recovery"] = pause_result["within_ten_seconds"]
        criteria["no_lost_claim"] = not losses
    return {
        "passed": all(criteria.values()),
        "failed_criteria": [name for name, ok in criteria.items() if not ok],
        "pause": pause_result,
        "valid": valid,
        "delay_valid": delay_ok,
        "empty_claims": misses,
        "lost_claims": measured_misses,
        "lost_claims_including_warmup_and_drain": len(losses),
        "longest_lost_claim_ms": max(
            (d["reserve_to_claim_ms"] for d in misses), default=None
        ),
        "recovered_jobs_completed": recovered,
        "loss_valid": loss_ok,
        "process_delay_ms": delays,
        "process_start_lag_seconds": [start_lag] + [p["start_lag"] for p in parts],
        "process_stop_lag_seconds": [lag] + [p["stop_lag"] for p in parts],
        "required_places": required_places(args) if not idle else None,
        "backlog": trend,
        "target_cell": not idle
        and args.servers == 16
        and args.rate == 300
        and args.seconds >= 120
        and args.delay_ms in (1, 2)
        and args.tenants == "one"
        and not args.unfit,
        "completed": completed,
        "offered": offered,
        "per_second": rate,
        "runs_per_second": rate,
        "sql_calls_per_second": sum(len(latencies[k]) for k in CALLS) / args.seconds,
        "target_runs_per_second": 0 if idle else args.rate,
        "target_sql_calls_per_second": 0 if idle else len(STEPS) * args.rate,
        "claim_connections": 0 if idle else args.processes,
        "prepared_connections": sum(p["connections"] for p in parts),
        "peak_places_per_worker": [peak for p in parts for peak in p["peaks"]],
        "pending_begin": pending0,
        "expired_at_end": expired,
        "pending_end": pending1,
        "per_second_counts": samples,
        "database_cpu_fraction": db_use,
        "driver_cpu_cores": sum(driver_use),
        "process_cpu_seconds": cpu_seconds,
        "process_cpu_cores": driver_use,
        "database_cpu_ms_per_completion": (cpu1 - cpu0) * 1000 / n
        if completed
        else None,
        "wal_bytes_per_completion": (final["wal"] - initial["wal"]) / n
        if completed
        else None,
        "transactions_per_completion": (final["xact_commit"] - initial["xact_commit"])
        / n
        if completed
        else None,
        "transactions_per_second": (final["xact_commit"] - initial["xact_commit"])
        / args.seconds,
        "sample_overrun_seconds": lag,
        "stats_overrun_seconds": stamp - end,
        "wait_samples": dict(waits),
        "waits_by_second": by_second,
        "storage_by_second": storage,
        "first_full_resource_estimate": resource,
        "longest_total_execution": largest if completed else None,
        "database_statements": statements,
        "latency_ms": latency_ms,
        "fairness": fairness(measured, start, args.seconds, args.tenants),
        "events_including_warmup_and_drain": trace.counts(),
    }
