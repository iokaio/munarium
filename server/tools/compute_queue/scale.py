# SPDX-License-Identifier: Apache-2.0
"""Open-loop offers and durable, prepared queue calls. No worker payloads."""

import asyncio
from collections import Counter, defaultdict
from contextlib import AsyncExitStack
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
    Trace,
    check,
)

STEPS = {
    "prepare": PREPARE,
    "enqueue": f"SELECT {ENQUEUE_NAME}(1,1,$1,$2,$3,2048,false,$4)",
    "ready": READY,
    "reserve": RESERVE,
    "claim": CLAIM,
    "seal": SEAL,
    "finish": FINISH,
    "cleanup": CLEAN,
}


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
        SELECT query,calls,total_exec_time,blk_read_time,blk_write_time
        FROM pg_stat_statements WHERE toplevel
          AND dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
    """)
    times = {}
    for name, sql in STEPS.items():
        rows = [r for r in statements if r["query"].startswith(sql.split("(")[0] + "(")]
        times[name] = [
            sum(r[k] for r in rows)
            for k in ("calls", "total_exec_time", "blk_read_time", "blk_write_time")
        ]
    return dict(row), times, usage, monotonic(), process_time()


def percentiles(samples):
    if not samples:
        return {}
    data = sorted(samples)
    return {
        f"p{p}": round(data[(len(data) - 1) * p // 100] * 1000, 3)
        for p in (50, 95, 99, 100)
    }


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


async def timer_overhead(seconds):
    # Calibrate once before warm-up. Include executor dispatch and event-loop
    # wakeup in the measured delay. Never trim more than half a millisecond.
    if not seconds:
        return 0
    actual = [await delay(seconds) for _ in range(16)]
    return min(0.0005, max(0, median(actual) - seconds))


def valid_delay(ms, measured):
    return bool(measured) and (
        abs(measured["p50"] - ms) <= 0.5 and measured["p95"] <= ms + 1
    )


def backlog(samples):
    # Compare disjoint windows. A single cycle crossing a sampling boundary
    # may change pending by one even when arrivals and service are balanced.
    width = min(10, len(samples) // 2)
    check(width >= 2, "insufficient backlog samples")
    first = median(row["pending"] for row in samples[:width])
    last = median(row["pending"] for row in samples[-width:])
    return {
        "window_seconds": width,
        "first_median": first,
        "last_median": last,
        "growing": last > first + 1,
    }


async def measure(args, db, options, members, workers, cpu):
    idle = args.mode == "idle"
    overhead = 0 if idle else await timer_overhead(args.delay_ms / 1000)
    trace = Trace()
    connected = members[:-1] if args.unfit else members
    labels = {}
    if not idle:
        await seed(args, db, members)
        for i in range(args.depth):
            job = "seed-" + str(i + 1)
            labels[job] = tenant(i, args.tenants)
            trace.record(job, "admit")
    scheduled = asyncio.Queue(maxsize=args.offer_rate * 30)
    events = []
    latencies = defaultdict(list)
    samples = []
    waits = Counter()
    start = end = float("inf")
    stop = asyncio.Event()
    issued = 0

    async def offer():
        nonlocal issued
        origin = monotonic()
        while not stop.is_set():
            due = origin + issued / args.offer_rate
            await delay(due - monotonic())
            if not stop.is_set():
                check(not scheduled.full(), "driver backlog exceeds 30 seconds")
                scheduled.put_nowait((issued, due))
                issued += 1

    async def drive(boot, prepared):
        async def call(name, *params):
            elapsed = await delay(args.delay_ms / 1000 - overhead)
            before = monotonic()
            row = await prepared[name].fetchrow(*params)
            now = monotonic()
            if start <= now < end:
                latencies[name].append(now - before)
                latencies["added_delay"].append(elapsed)
            return row

        ticket = 0
        while True:
            item = await scheduled.get()
            if item is None:
                return
            i, due = item
            if start <= due < end:
                latencies["schedule_lag"].append(monotonic() - due)
            actor = connected[i % len(connected)]
            job = "run-" + str(i)
            labels[job] = tenant(i, args.tenants)
            await call("prepare", job, labels[job], job, actor)
            trace.record(job, "admit")
            check(
                (await call("enqueue", actor, job, "standard", args.wait_ms))[0]
                == "waiting",
                "enqueue",
            )
            check((await call("ready", actor, job))[0], "readiness")
            ticket += 1
            decision, owner = await call(
                "reserve", actor, boot, ticket, connected, ["standard"], 2
            )
            check(decision == "reserved" and owner in connected, "reservation")
            claim = await call("claim", owner, boot, ticket)
            check(claim, "claim")
            inv, gen, _ = claim
            key = (inv, owner, gen, boot, ticket)
            check((await call("seal", *key, 900))[0], "seal")
            for event in ("seal", "send", "receive", "start"):
                trace.record(inv, event)
            await call("finish", *key, "completed")
            trace.record(inv, "release")
            check((await call("cleanup", boot, ticket, gen))[0], "cleanup")
            now = monotonic()
            events.append((now, labels[inv]))
            if start <= now < end:
                latencies["cycle"].append(now - due)

    async def sample():
        while not stop.is_set():
            values = await db.fetch("""
                SELECT coalesce(wait_event_type,'active') AS kind,count(*) AS n
                FROM pg_stat_activity WHERE datname=current_database() AND state='active'
                AND pid<>pg_backend_pid() GROUP BY 1
            """)
            for row in values:
                waits[row["kind"]] += row["n"]
            if len(samples) <= int(monotonic() - start) and monotonic() < end:
                samples.append(
                    {
                        "second": len(samples),
                        "pending": issued - len(events),
                        "unsent": scheduled.qsize(),
                        "done": len(events),
                    }
                )
            await asyncio.sleep(0.1)

    async with AsyncExitStack() as stack:
        if args.snapshot:
            snapshot = await asyncpg.connect(**options)
            stack.push_async_callback(snapshot.close)
            await stack.enter_async_context(
                snapshot.transaction(isolation="repeatable_read", readonly=True)
            )
            await snapshot.fetchval("SELECT count(*) FROM cq_run")
        scripts = []
        for boot in workers:
            conn = await asyncpg.connect(**options)
            stack.push_async_callback(conn.close)
            scripts.append(
                (boot, {name: await conn.prepare(sql) for name, sql in STEPS.items()})
            )
        async with asyncio.TaskGroup() as group:
            if not idle:
                group.create_task(offer())
                for boot, script in scripts:
                    group.create_task(drive(boot, script))
            if idle:
                # Park each scripted worker after the one empty lookup.
                for boot, script in scripts:
                    decision, _ = await script["reserve"].fetchrow(
                        connected[0], boot, 1, connected, ["standard"], 2
                    )
                    check(decision == "empty", "idle lookup")
            await asyncio.sleep(args.warmup)
            initial, steps0, cpu0, start, host0 = await stats(db, cpu)
            end = start + args.seconds
            pending0 = issued - len(events)
            issued0 = issued
            if not idle:
                group.create_task(sample())
            await asyncio.sleep(max(0, end - monotonic()))
            pending1 = issued - len(events)
            offered = issued - issued0
            lag = max(0, monotonic() - end)
            stop.set()
            # Drain outstanding work outside the timing window. Never count it
            # toward throughput. The steady-state rate uses cleanup confirmations.
            for _ in workers:
                await scheduled.put(None)
            final, steps1, cpu1, stamp, host1 = await stats(db, cpu)
    measured = [(t, label) for t, label in events if start <= t < end]
    completed = len(measured)
    n = max(1, completed)
    db_use = (cpu1 - cpu0) / (args.cpus * args.seconds)
    driver_use = (host1 - host0) / args.seconds
    statements = {}
    for stage in STEPS:
        calls, elapsed, reads, writes = [
            b - a for a, b in zip(steps0[stage], steps1[stage])
        ]
        statements[stage] = {
            "calls": calls,
            "execution_ms": round(elapsed, 3),
            "block_io_ms": round(reads + writes, 3),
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
    trend = None if idle else backlog(samples)
    growing = bool(trend and trend["growing"])
    delay_ok = idle or valid_delay(args.delay_ms, percentiles(latencies["added_delay"]))
    valid = (
        delay_ok
        and driver_use < 0.95
        and lag < 0.1
        and (idle or len(samples) == args.seconds)
    )
    resource = "none observed"
    if not valid:
        resource = "invalid driver timing or CPU"
    elif db_use >= 0.95:
        resource = "database CPU"
    elif driver_use >= 0.95:
        resource = "driver CPU"
    elif growing or (not idle and rate < args.rate):
        resource = "worker concurrency or delay"
        if waits and waits.most_common(1)[0][0] in ("Lock", "IO", "LWLock"):
            resource = "database " + waits.most_common(1)[0][0]
    if db_use > 0.5 and resource == "none observed":
        resource = "database CPU headroom below target"
    passed = (
        final["deadlocks"] == initial["deadlocks"]
        and valid
        and (
            idle
            or (rate >= args.rate and not growing and not expired and db_use <= 0.5)
        )
    )
    return {
        "passed": passed,
        "valid": valid,
        "delay_valid": delay_ok,
        "timer_overhead_ms": overhead * 1000,
        "backlog": trend,
        "target_cell": not idle
        and args.servers == 16
        and args.rate == 300
        and args.seconds >= 60
        and args.delay_ms in (1, 2)
        and args.tenants == "one"
        and not args.unfit,
        "completed": completed,
        "offered": offered,
        "per_second": rate,
        "pending_begin": pending0,
        "expired_at_end": expired,
        "pending_end": pending1,
        "per_second_counts": samples,
        "database_cpu_fraction": db_use,
        "driver_cpu_cores": driver_use,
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
        "sample_overrun_seconds": stamp - end,
        "wait_samples": dict(waits),
        "first_full_resource_estimate": resource,
        "longest_total_execution": largest if completed else None,
        "database_statements": statements,
        "latency_ms": {k: percentiles(v) for k, v in latencies.items()},
        "fairness": fairness(measured, start, args.seconds, args.tenants),
        "events_including_warmup_and_drain": trace.counts(),
    }
