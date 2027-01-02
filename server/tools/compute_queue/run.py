# SPDX-License-Identifier: Apache-2.0
"""Scripted queue callers with one private PostgreSQL instance per invocation."""

import argparse
import asyncio
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import uuid
from contextlib import asynccontextmanager
from pathlib import Path
from time import monotonic, sleep

import asyncpg

from cases import ENQUEUE_NAME, MIGRATIONS, Failure, check, scenarios
from rounds import MIGRATION, exercise
from scale import measure, pool_size, required_places

ROOT = Path(__file__).resolve().parent
IMAGE = "pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b"


def docker(*args, env=None):
    return subprocess.run(
        ["docker", *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
        check=True,
    ).stdout.strip()


def cpu_seconds(container):
    raw = docker(
        "exec",
        container,
        "sh",
        "-ec",
        "if test -f /sys/fs/cgroup/cpuacct/cpuacct.usage; then cat /sys/fs/cgroup/cpuacct/cpuacct.usage; "
        "else cat /sys/fs/cgroup/cpu.stat; fi",
    )
    if raw.isdigit():
        return int(raw) / 1e9
    return int(dict(line.split() for line in raw.splitlines())["usage_usec"]) / 1e6


def pause_database(container, name):
    check(
        docker("inspect", "-f", "{{.Name}}", container) == "/" + name, "pause identity"
    )
    before = monotonic()
    try:
        docker("pause", name)
        frozen = monotonic()
        sleep(1)
    finally:
        resume = monotonic()
        docker("unpause", container)
    return before, frozen, resume, monotonic()


@asynccontextmanager
async def cluster(args):
    password = secrets.token_hex(32)
    name = args.prefix + "-" + uuid.uuid4().hex
    container = docker(
        "run",
        "--rm",
        "--pull=never",
        "-d",
        "--name",
        name,
        "--memory=2g",
        "--memory-swap=2g",
        "--cpus",
        str(args.cpus),
        "-p",
        "127.0.0.1::5432",
        "-e",
        "POSTGRES_PASSWORD",
        IMAGE,
        "-c",
        "fsync=on",
        "-c",
        "synchronous_commit=on",
        "-c",
        "full_page_writes=on",
        "-c",
        "shared_preload_libraries=pg_stat_statements",
        "-c",
        "track_io_timing=on",
        "-c",
        "track_wal_io_timing=on",
        "-c",
        "log_autovacuum_min_duration=0",
        "-c",
        f"max_connections={max(100, pool_size(args) + args.processes + 12)}",
        env=dict(os.environ, POSTGRES_PASSWORD=password),
    )
    check(re.fullmatch("[a-f0-9]{64}", container), "container identity")
    try:
        binding = docker("port", container, "5432/tcp")
        check(binding.startswith("127.0.0.1:"), "database binding")
        options = {
            "host": "127.0.0.1",
            "port": int(binding.split(":")[1]),
            "user": "postgres",
            "password": password,
            "database": "postgres",
            "ssl": False,
            "command_timeout": 60,
        }
        async with asyncio.timeout(60):
            while True:
                try:
                    db = await asyncpg.connect(**options)
                    break
                except (
                    OSError,
                    asyncpg.CannotConnectNowError,
                    asyncpg.ConnectionDoesNotExistError,
                ):
                    await asyncio.sleep(0.25)
        try:
            files = sorted(MIGRATIONS.glob("*.sql"))
            check(
                any(p.name == "0135_compute_queue.sql" for p in files),
                "queue migration",
            )
            fingerprint = hashlib.sha256()
            if args.mode == "rounds":
                files = [p for p in files if p.name <= MIGRATION]
                check(files[-1].name == MIGRATION, "missing readiness migration")
            for path in files + [ROOT / "fixture.sql"]:
                sql = path.read_bytes()
                fingerprint.update(sql)
                if args.mode == "rounds" and path.name == MIGRATION:
                    continue  # Applied while the old readiness transaction is open.
                async with db.transaction():
                    await db.execute(sql.decode("utf-8"))
            if args.mode == "smoke":
                await db.execute((ROOT / "observer.sql").read_text(encoding="utf-8"))
            settings = dict(
                await db.fetchrow("""
                SELECT current_setting('fsync') fsync,
                       current_setting('synchronous_commit') synchronous_commit,
                       current_setting('full_page_writes') full_page_writes
            """)
            )
            check(set(settings.values()) == {"on"}, "durable commits")
            print(
                json.dumps(
                    {
                        "configuration": vars(args),
                        "image": IMAGE,
                        "settings": settings,
                        "sql_sha256": fingerprint.hexdigest(),
                        "enqueue": ENQUEUE_NAME,
                        "migrations": len(files),
                        "scope": "scripted owners and workers, real queue SQL",
                        "joined": "unrun",
                    }
                ),
                flush=True,
            )
            yield (
                db,
                options,
                lambda: cpu_seconds(container),
                lambda: pause_database(container, name),
            )
        finally:
            await db.close()
    finally:
        check(
            docker("inspect", "-f", "{{.Name}}", container) == "/" + name,
            "cleanup identity",
        )
        docker("rm", "-f", "-v", container)


async def run(args):
    async with cluster(args) as (db, options, cpu, pause):
        members = [uuid.uuid4() for _ in range(args.servers)]
        workers = [uuid.uuid4() for _ in range(args.workers)]
        # Each occupied place may have enqueued a job before taking a head.
        places = args.places if args.mode == "scale" else 1
        capacity = args.depth + args.workers * max(2, places) + 16
        await db.execute(
            "INSERT INTO cq_queue(environment_id,queue_name) VALUES('trial','default')"
        )
        await db.execute(
            """INSERT INTO cq_gate(queue_id,enabled,max_waiting,tenant_max,wait_ms)
                         VALUES(1,true,$1,$1,$2)""",
            capacity,
            args.wait_ms,
        )
        if ENQUEUE_NAME == "cq_enqueue_v3":
            await db.execute(
                """UPDATE cq_gate SET configured_length=$1,configured_tenant=$1,
                     configured_token=1,per_server=$2,waiting_target=$1,tenant_target=$1,token_target=1
                     WHERE queue_id=1""",
                capacity,
                max(1, capacity // args.servers),
            )
        await db.execute(
            """INSERT INTO cq_owner SELECT 1, id, now()+interval '2 hours',NULL
                         FROM unnest($1::uuid[]) id""",
            members,
        )
        await db.execute(
            """INSERT INTO cq_worker SELECT 1, id, 0, now()+interval '2 hours', true
                         FROM unnest($1::uuid[]) id""",
            workers,
        )
        if args.mode == "rounds":
            async with asyncio.timeout(45):
                report = await exercise(db, options, members[0], workers[0])
        elif args.mode in ("scale", "idle"):
            report = await measure(args, db, options, members, workers, cpu, pause)
        else:
            report = await scenarios(args, db, options, members, workers)
            if args.mode == "smoke":
                check(
                    await db.fetchval(
                        "SELECT count(*) FROM trial_seen WHERE phase='sealed'"
                    )
                    == 1,
                    "seal observer",
                )
                check(
                    await db.fetchval("SELECT sum(matches) FROM trial_seen") == 0,
                    "queue content",
                )

        check(
            await db.fetchval("SELECT trial_consistent()"), "final places and receipts"
        )
    print(json.dumps(report), flush=True)
    check(report["passed"], "acceptance criteria")


def positive(value):
    n = int(value)
    if n < 1:
        raise argparse.ArgumentTypeError("expected a positive count")
    return n


def parse():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "mode", choices=["smoke", "failures", "containment", "scale", "idle", "rounds"]
    )
    parser.add_argument(
        "--control", choices=["duplicate-start", "early-send", "stale-release"]
    )
    parser.add_argument("--prefix", default="compute-queue")
    parser.add_argument("--servers", type=positive, default=16)
    parser.add_argument("--workers", type=positive, default=32)
    parser.add_argument(
        "--places",
        type=positive,
        default=8,
        help="concurrent cycles per worker in scale",
    )
    parser.add_argument(
        "--processes", type=positive, default=1, help="scale driver processes"
    )
    parser.add_argument(
        "--expected-ms", type=positive, help="expected time per occupied place in ms"
    )
    parser.add_argument("--cpus", type=positive, default=4)
    parser.add_argument("--depth", type=positive, default=128)
    parser.add_argument("--rate", type=positive, default=300)
    parser.add_argument("--offer-rate", type=positive)
    parser.add_argument("--wait-ms", type=positive)
    parser.add_argument("--delay-ms", type=int, choices=[0, 1, 2], default=1)
    parser.add_argument("--seconds", type=positive, default=60)
    parser.add_argument("--warmup", type=positive, default=10)
    parser.add_argument("--tenants", choices=["one", "mixed", "even"], default="one")
    parser.add_argument("--snapshot", action="store_true")
    parser.add_argument("--unfit", action="store_true")
    parser.add_argument(
        "--pause", action="store_true", help="freeze this trial database for one second"
    )
    args = parser.parse_args()
    if args.pause and (args.mode != "scale" or args.seconds < 120):
        parser.error("pause needs a scale trial of at least 120 seconds")
    if not re.fullmatch("[a-z0-9][a-z0-9-]{0,47}", args.prefix):
        parser.error(
            "use a short lowercase container prefix with letters, digits and dashes"
        )
    args.offer_rate = args.offer_rate or (args.rate * 105 + 99) // 100
    if args.offer_rate <= args.rate:
        parser.error("the offered rate must exceed the target")
    duration = args.seconds + args.warmup
    if args.mode == "scale":
        if args.processes > min(args.workers, args.servers - int(args.unfit)):
            parser.error("each process needs a worker and a connected Server")
        args.expected_ms = args.expected_ms or 61 + 8 * (args.delay_ms - 1)
        required = required_places(args)
        if args.workers * args.places < required:
            parser.error(f"need at least {required} places including 50% reserve")
        if (args.workers // args.processes) * args.places < required_places(
            args, args.processes
        ):
            parser.error("too few places for the smallest process share")
        args.wait_ms = args.wait_ms or (duration + 120) * 1000
        if args.wait_ms <= duration * 1000 or args.wait_ms >= 7200000:
            parser.error(
                "use a wait longer than warm-up and measurement and below the two-hour fixture lifetime"
            )
        if args.seconds < 4:
            parser.error("the backlog comparison needs at least four seconds")
    elif args.processes != 1 or args.expected_ms:
        parser.error("process count and expected duration apply only to scale")
    elif args.wait_ms:
        parser.error("only scale accepts a wait override")
    else:
        args.wait_ms = 30000
    if args.mode == "rounds":
        args.wait_ms = 120000
        args.depth = 550
    if args.control and args.mode != "smoke":
        parser.error("controls run on smoke only")
    if args.snapshot and (args.mode != "scale" or args.seconds < 600):
        parser.error("an old snapshot requires a scale run of at least 600 seconds")
    if args.unfit and (args.mode != "scale" or args.servers < 2 or args.depth < 2001):
        parser.error(
            "unfit heads need scale with two or more owners and depth above 2000"
        )
    return args


def report_failure(kind, exc, traceback):
    # Only our own fixed descriptions may appear in a receipt.
    while isinstance(exc, BaseExceptionGroup):
        exc = exc.exceptions[0]
    error = str(exc) if isinstance(exc, Failure) else type(exc).__name__
    print(
        json.dumps(
            {
                "passed": False,
                "error": error,
                "sqlstate": getattr(exc, "sqlstate", None),
            }
        ),
        file=sys.stderr,
    )


if __name__ == "__main__":
    sys.excepthook = report_failure
    asyncio.run(run(parse()))
