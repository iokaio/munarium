# SPDX-License-Identifier: Apache-2.0
"""Check observable queue state and independent scripted transport events."""

import asyncio
import uuid
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

import asyncpg


class Failure(Exception):
    pass


def check(ok, step):
    if not ok:
        raise Failure(step)


PREPARE = "SELECT trial_prepare($1,$2,$3,$4)"
MIGRATIONS = Path(__file__).resolve().parents[2] / "src/munarium-store-pg/migrations"
ENQUEUE_NAME = (
    "cq_enqueue_v3"
    if (MIGRATIONS / "0146_compute_queue_policy.sql").exists()
    else "cq_enqueue_v2"
)
ENQUEUE = f"SELECT {ENQUEUE_NAME}(1,1,$1,$2,$3,2048,false,30000)"
READY = "SELECT cq_source_ready_v2(1,$1,$2)"
RESERVE = "SELECT * FROM cq_reserve_v2(1,1,$1,$2,$3,$4,$5,$6)"
CLAIM = "SELECT * FROM cq_claim_v2(1,$1,$2,$3)"
SEAL = "SELECT cq_seal_v2(1,$1,$2,$3,$4,$5,$6)"
FINISH = "SELECT trial_finish($1,$2,$3,$4,$5,$6)"
CLEAN = "SELECT cq_cleaned_v2(1,$1,$2,$3)"
RETURN = "SELECT cq_return_v2(1,$1,$2,$3,$4,$5,true)"


@dataclass
class Trace:
    events: Counter = field(default_factory=Counter)

    def record(self, job, event):
        self.events[job, event] += 1
        check(self.events[job, event] == 1, "duplicate " + event)
        predecessor = {
            "seal": "admit",
            "send": "seal",
            "receive": "send",
            "start": "receive",
            "release": "start",
        }.get(event)
        if predecessor:
            check(self.events[job, predecessor] == 1, event + " before " + predecessor)
        if event in ("send", "release"):
            check(not self.events[job, "revoked"], "stale " + event)

    def counts(self):
        totals = Counter()
        for (_, event), n in self.events.items():
            totals[event] += n
        return dict(totals)


async def expire(db, job):
    # Advance just this fixture's deadlines without changing the Server clock.
    await db.execute(
        """
        UPDATE cq_run SET expire_at=now()-interval '1 second',
          wait_end=CASE WHEN wait_end IS NOT NULL THEN now()-interval '1 second' END,
          run_end=CASE WHEN run_end IS NOT NULL THEN now()-interval '1 second' END
          WHERE invocation_id=$1
    """,
        job,
    )
    check(await db.fetchval("SELECT cq_recover_v2(1,10)") == 1, "recover due run")


async def scenarios(args, db, options, members, workers):
    cases = ["success"]
    if args.mode == "failures":
        cases += [
            "admission-disconnect",
            "waiting-expiry",
            "claim-expiry",
            "lost-ready",
            "ticket-race",
            "cancel",
            "seal-rollback",
            "seal-ack-lost",
            "after-open",
            "mid-upload",
            "child-loss",
            "completion-rollback",
            "completion-ack-lost",
            "lost-cleanup",
            "owner-death",
        ]
    if args.mode == "containment":
        cases += [
            "wrong-owner",
            "wrong-generation",
            "wrong-worker",
            "no-fit",
            "not-ready",
            "revoked-before-seal",
            "revoked-before-release",
            "wrong-cleanup",
            "token-held",
        ]
    if args.mode != "smoke":
        check(len(workers) >= 2, "need two workers")
    return await run_cases(args, db, options, members, workers, cases)


async def run_cases(args, db, options, members, workers, cases):
    trace = Trace()
    done = []
    ticket = 0
    owner, worker = members[0], workers[0]
    other = members[-1] if len(members) > 1 else uuid.uuid4()
    for i, case in enumerate(cases):
        job = "trial-" + str(i)
        token = "t" + str(i)
        # Every database operation is its own acknowledged transaction unless
        # the case deliberately interrupts it before commit.
        if case == "admission-disconnect":
            writer = await asyncpg.connect(**options)
            try:
                await writer.execute("BEGIN")
                await writer.fetchval(PREPARE, job, "one", token, owner)
            finally:
                writer.terminate()
            check(
                not await db.fetchval(
                    "SELECT EXISTS(SELECT FROM mcp_invocations WHERE invocation_id=$1)",
                    job,
                ),
                case,
            )
        await db.fetchval(PREPARE, job, "one", token, owner)
        trace.record(job, "admit")
        check(
            await db.fetchval(ENQUEUE, owner, job, "standard") == "waiting", "enqueue"
        )
        if case == "waiting-expiry":
            await expire(db, job)
            check(not await db.fetchval(READY, owner, job), case)
        else:
            if case == "not-ready":
                ticket += 1
                decision, _ = await db.fetchrow(
                    RESERVE, owner, worker, ticket, members, ["standard"], 2
                )
                check(decision == "empty", case)
                check(not await db.fetchval(READY, other, job), case)
            check(await db.fetchval(READY, owner, job), "ready")
            if case == "no-fit":
                ticket += 1
                decision, _ = await db.fetchrow(
                    RESERVE, owner, worker, ticket, members, ["large"], 2
                )
                check(decision == "empty", case)
            ticket += 1
            offer = (owner, worker, ticket, members, ["standard"], 2)
            if case == "ticket-race":
                peer = await asyncpg.connect(**options)
                try:
                    decisions = await asyncio.gather(
                        db.fetchrow(RESERVE, *offer), peer.fetchrow(RESERVE, *offer)
                    )
                    check(
                        sorted(row["decision"] for row in decisions)
                        == ["reserved", "stale"],
                        case,
                    )
                finally:
                    await peer.close()
            else:
                check(
                    tuple(await db.fetchrow(RESERVE, *offer)) == ("reserved", owner),
                    "reservation",
                )
            if case == "wrong-owner":
                check(not await db.fetchrow(CLAIM, other, worker, ticket), case)
            claim = await db.fetchrow(CLAIM, owner, worker, ticket)
            check(claim and claim["inv"] == job, "claim")
            generation = claim["generation"]
            key = (job, owner, generation, worker, ticket)
            if case in ("claim-expiry", "lost-ready"):
                check(not await db.fetchval(SEAL, *key, 200), "ready margin")
                if case == "claim-expiry":
                    await db.execute(
                        "UPDATE cq_run SET claim_end=now(),expire_at=now() WHERE invocation_id=$1",
                        job,
                    )
                    check(await db.fetchval("SELECT cq_recover_v2(1,1)") == 1, case)
                else:
                    check(await db.fetchval(RETURN, *key), case)
                check(not await db.fetchval(SEAL, *key, 900), "returned generation")
                check(
                    (await db.fetchrow(RESERVE, *offer))["decision"] == "stale",
                    "spent ticket",
                )
                await db.execute(
                    "UPDATE cq_run SET eligible_at=now() WHERE invocation_id=$1", job
                )
                ticket += 1
                check(
                    (
                        await db.fetchrow(
                            RESERVE, owner, worker, ticket, members, ["standard"], 2
                        )
                    )["decision"]
                    == "reserved",
                    "reclaim",
                )
                fresh = await db.fetchrow(CLAIM, owner, worker, ticket)
                check(fresh and fresh["generation"] > generation, "fresh generation")
                generation = fresh["generation"]
                key = (job, owner, generation, worker, ticket)
            if case == "owner-death":
                await db.execute(
                    "UPDATE cq_owner SET alive_until=now() WHERE owner=$1", owner
                )
                check(await db.fetchval("SELECT cq_mark_dead_v2(1,$1)", owner), case)
                check(not await db.fetchval(SEAL, *key, 900), case)
                check(await db.fetchval("SELECT cq_recover_v2(1,1)") == 1, case)
                check(
                    not await db.fetchval("SELECT cq_heartbeat_v2(1,$1)", owner), case
                )
            elif case in ("cancel", "revoked-before-seal"):
                if case.startswith("revoked"):
                    trace.record(job, "revoked")
                detail = "cancelled" if case == "cancel" else "refused"
                await db.fetchval(FINISH, *key, detail)
                check(not await db.fetchval(SEAL, *key, 900), case)
            else:
                await transfer(
                    args, db, options, trace, case, key, other, workers[-1], token
                )
        check(await db.fetchval("SELECT trial_consistent()"), "places and receipts")
        check(
            await db.fetchval("SELECT count(*) FROM cq_run") == 0, "remaining queue row"
        )
        check(
            await db.fetchval(
                "SELECT count(*) FROM mcp_compute_completions WHERE invocation_id=$1",
                job,
            )
            == 1,
            "missing completion",
        )
        detail, summary = await db.fetchrow(
            """SELECT c.outcome, i.outcome FROM mcp_compute_completions c
               JOIN mcp_invocations i USING(invocation_id,tenant_id)
               WHERE invocation_id=$1""",
            job,
        )
        expected = "completed"
        if case in ("waiting-expiry", "revoked-before-seal", "owner-death"):
            expected = "refused"
        elif case == "cancel":
            expected = "cancelled"
        elif case in ("after-open", "mid-upload", "child-loss"):
            expected = "failed"
        elif case in ("seal-ack-lost", "revoked-before-release"):
            expected = "withheld"
        check(detail == expected, "terminal outcome")
        expected_summary = (
            expected if expected in ("completed", "refused") else "withheld"
        )
        check(summary == expected_summary, "invocation summary")
        check(
            trace.events[job, "release"]
            == int(expected == "completed" and case != "completion-ack-lost"),
            "release count",
        )
        if args.control == "duplicate-start":
            trace.record(job, "start")
        done.append(case)
    if args.mode == "containment" and len(members) > 1:
        await scheduling(db, members, workers, ticket, trace)
        done += ["restricted membership", "one-place backlog", "large drain"]
    return {"passed": True, "cases": done, "events": trace.counts(), "scale": "unrun"}


async def transfer(args, db, options, trace, case, key, other, peer, token):
    job, owner, generation, worker, ticket = key
    if case in ("wrong-generation", "wrong-worker", "wrong-owner"):
        bad = (
            job,
            other if case == "wrong-owner" else owner,
            generation + int(case == "wrong-generation"),
            peer if case == "wrong-worker" else worker,
            ticket,
        )
        check(not await db.fetchval(SEAL, *bad, 900), case)
    if case == "seal-rollback":
        writer = await asyncpg.connect(**options)
        try:
            await writer.execute("BEGIN")
            check(await writer.fetchval(SEAL, *key, 900), case)
        finally:
            writer.terminate()
    if args.control == "early-send":
        trace.record(job, "send")
    check(await db.fetchval(SEAL, *key, 900), "seal")
    check(not await db.fetchval(RETURN, *key), "sealed requeue")
    check(not await db.fetchval(SEAL, *key, 900), "second seal")
    if case == "seal-ack-lost":
        # Script the sender losing the acknowledgment. It must send nothing.
        await expire(db, job)
    else:
        trace.record(job, "seal")
        trace.record(job, "send")
        if case != "after-open":
            trace.record(job, "receive")
        if case not in ("after-open", "mid-upload"):
            trace.record(job, "start")
        if case == "revoked-before-release" or args.control == "stale-release":
            trace.record(job, "revoked")
        outcome = "completed"
        if case in ("after-open", "mid-upload", "child-loss"):
            outcome = "failed"
        elif case == "revoked-before-release":
            outcome = "withheld"
        if case == "completion-rollback":
            writer = await asyncpg.connect(**options)
            try:
                await writer.execute("BEGIN")
                await writer.fetchval(FINISH, *key, outcome)
            finally:
                writer.terminate()
        await db.fetchval(FINISH, *key, outcome)
        if outcome == "completed" and case != "completion-ack-lost":
            trace.record(job, "release")
    cleanup = (worker, ticket, generation)
    if case == "wrong-cleanup":
        check(not await db.fetchval(CLEAN, worker, ticket, generation + 1), case)
        check(not await db.fetchval(CLEAN, peer, ticket, generation), case)
    if case == "token-held":
        second = job + "-held"
        await db.fetchval(PREPARE, second, "one", token, owner)
        trace.record(second, "admit")
        check(await db.fetchval(ENQUEUE, owner, second, "standard") == "token", case)
        await expire(db, second)
    if case == "lost-cleanup":
        await expire(db, job)
    else:
        check(await db.fetchval(CLEAN, *cleanup), "confirmed cleanup")
    check(not await db.fetchval(CLEAN, *cleanup), "second cleanup")


async def scheduling(db, members, workers, ticket, trace):
    # The first owner has a heartbeat but cannot claim. Two lost offers
    # consume the backlog of a worker with one usable place.
    silent, live = members[:2]
    worker, spare = workers[:2]
    for i, (actor, profile) in enumerate(
        [
            (silent, "standard"),
            (silent, "standard"),
            (live, "standard"),
            (live, "large"),
        ]
    ):
        job = f"schedule-{i}"
        await db.fetchval(PREPARE, job, "one", job, actor)
        trace.record(job, "admit")
        check(
            await db.fetchval(ENQUEUE, actor, job, profile) == "waiting",
            "schedule admission",
        )
        check(await db.fetchval(READY, actor, job), "schedule readiness")
    for expected in ["reserved", "reserved", "limited"]:
        ticket += 1
        decision, owner = await db.fetchrow(
            RESERVE, live, worker, ticket, members, ["standard"], 2
        )
        check(
            decision == expected
            and (owner == silent if decision == "reserved" else owner is None),
            "unsealed backlog",
        )
    await db.execute(
        "UPDATE cq_progress SET advanced_at=now()-interval '2 seconds',full_at=now()-interval '2 seconds' WHERE queue_id=1"
    )
    check(
        tuple(await db.fetchrow(RESERVE, live, spare, 1, [live], ["standard"], 2))
        == ("reserved", live),
        "connected owner made no progress",
    )
    check(
        await db.fetchval("""SELECT highest >= fair_round FROM cq_progress JOIN cq_run USING(queue_id)
        WHERE invocation_id='schedule-2'"""),
        "restricted fair round",
    )
    await db.execute(
        "UPDATE cq_run SET queued_at=now()-interval '2 seconds' WHERE invocation_id='schedule-3'"
    )
    check(
        await db.fetchval("SELECT cq_drain_v2(1,$1,$2)", spare, [live]),
        "aged large demand",
    )
    check(
        tuple(await db.fetchrow(RESERVE, live, spare, 2, [live], ["large"], 2))
        == ("reserved", live),
        "large reservation",
    )
    check(
        await db.fetchval("SELECT count(*) FROM cq_drain") == 0, "release drain permit"
    )
    for i in range(4):
        await expire(db, f"schedule-{i}")
    check(await db.fetchval("SELECT count(*) FROM cq_run") == 0, "schedule cleanup")
    check(await db.fetchval("SELECT trial_consistent()"), "schedule places")
