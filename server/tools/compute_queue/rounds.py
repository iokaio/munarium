# SPDX-License-Identifier: Apache-2.0
"""Concurrent readiness during a rolling migration on a private database."""

import asyncio
from contextlib import AsyncExitStack
from time import monotonic

import asyncpg

from cases import CLAIM, MIGRATIONS, PREPARE, READY, RESERVE, check

MIGRATION = "0179_compute_ready.sql"
RIGHTS = """
    SELECT oid, proowner, proacl, proconfig FROM pg_proc
    WHERE oid='cq_source_ready_v2(bigint,uuid,text)'::regprocedure
"""
ENQUEUE = "SELECT cq_enqueue_v3(1,1,$1,$2,'standard',2048,$3,120000)"


async def exercise(db, options, owner, worker):
    async def prepare(job, tenant, enqueue=True):
        await db.fetchval(PREPARE, job, tenant, job, owner)
        if enqueue:
            check(await db.fetchval(ENQUEUE, owner, job, False) == "waiting", "enqueue")

    async def ready(conn, job):
        check(await conn.fetchval(READY, owner, job), "ready")

    async def take(ticket, job):
        decision, selected = await db.fetchrow(
            RESERVE, owner, worker, ticket, [owner], ["standard"], 32
        )
        check((decision, selected) == ("reserved", owner), "reservation")
        check(await db.fetchval(CLAIM, owner, worker, ticket) == job, "claim order")

    async with AsyncExitStack() as stack:

        async def connect():
            conn = await asyncpg.connect(**options)
            stack.push_async_callback(conn.close)
            return conn

        old = await connect()
        before = await db.fetchrow(RIGHTS)
        await prepare("old", "transition")
        await prepare("new", "transition")
        async with old.transaction():
            await ready(old, "old")
            async with db.transaction():
                await db.execute((MIGRATIONS / MIGRATION).read_text(encoding="utf-8"))
            check(before == await db.fetchrow(RIGHTS), "identity, grants and path")
            await ready(db, "new")
        check(
            await db.fetchval("SELECT count(DISTINCT fair_round) FROM cq_run") == 1,
            "rollout tie",
        )
        await take(1, "old")
        await take(2, "new")

        # Hold independent transactions open until every allocation is visible
        # to its own session. The inline enqueue must skip the same keys.
        writers = [await connect() for _ in range(12)]
        for i in range(len(writers)):
            await prepare(f"hot-{i}", "hot")
        await prepare("inline", "hot", enqueue=False)
        await prepare("quiet", "quiet")
        await prepare("quiet-2", "quiet")
        txs = [conn.transaction() for conn in writers]
        for tx in txs:
            await tx.start()
        await ready(writers[0], "hot-0")
        await asyncio.gather(
            *(ready(conn, f"hot-{i}") for i, conn in enumerate(writers[1:], 1))
        )
        check(await db.fetchval(ENQUEUE, owner, "inline", True) == "waiting", "inline")
        await ready(db, "quiet")
        await ready(db, "quiet-2")
        # Disconnect before commit. No other session has to fill the hole.
        writers[0].terminate()
        for tx in reversed(txs[1:]):
            await tx.commit()
        check(
            not await db.fetchval(
                "SELECT source_ready FROM cq_run WHERE invocation_id='hot-0'"
            ),
            "uncommitted readiness escaped",
        )
        rows = await db.fetch("""
            SELECT invocation_id, fair_round FROM cq_run
            WHERE tenant_id='hot' AND source_ready ORDER BY fair_round
        """)
        floor = await db.fetchval(
            "SELECT fair_round FROM cq_run WHERE invocation_id='quiet'"
        )
        check(
            [r["fair_round"] for r in rows] == list(range(floor + 1, floor + 13))
            and rows[-1]["invocation_id"] == "inline",
            "distinct turns after gap",
        )
        await take(3, "quiet")
        await take(4, rows[0]["invocation_id"])
        await take(5, "quiet-2")
        await take(6, rows[1]["invocation_id"])

        # Hold hundreds of keys with one backend. The timed backend cannot
        # see those rows, and must skip every one of their uncommitted turns.
        holder = await connect()
        await db.execute("""
            CREATE FUNCTION held_jobs(actor uuid, lo int, hi int, mark boolean)
            RETURNS void LANGUAGE plpgsql AS $$
            DECLARE job text;
            BEGIN
              FOR i IN lo..hi LOOP
                job := 'cost-' || i;
                IF mark THEN
                  IF NOT cq_source_ready_v2(1, actor, job) THEN RAISE EXCEPTION 'ready'; END IF;
                ELSE
                  PERFORM trial_prepare(job,'cost',job,actor);
                  IF cq_enqueue_v3(1,1,actor,job,'standard',2048,false,120000)<>'waiting'
                    THEN RAISE EXCEPTION 'enqueue'; END IF;
                END IF;
              END LOOP;
            END; $$;
        """)
        await db.execute("SELECT held_jobs($1,1,501,false)", owner)
        times = {}
        async with holder.transaction():
            base = await db.fetchval("SELECT highest FROM cq_progress WHERE queue_id=1")
            for lo, hi in ((1, 300), (301, 500)):
                await holder.execute("SELECT held_jobs($1,$2,$3,true)", owner, lo, hi)
                tx = db.transaction()
                await tx.start()
                started = monotonic()
                await ready(db, "cost-501")
                times[hi] = (monotonic() - started) * 1000
                check(
                    await db.fetchval(
                        "SELECT fair_round FROM cq_run WHERE invocation_id='cost-501'"
                    )
                    == base + hi + 1,
                    "probe skipped held keys",
                )
                await tx.rollback()
        return {"passed": True, "held_ready_ms": times, "held_sessions": 1}
