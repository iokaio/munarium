# SPDX-License-Identifier: Apache-2.0
"""Session turns in ranges: numbers, update from 1.6, removal, locks and size.

CHECK_POSTGRES_URL names a disposable PostgreSQL 16 with pgvector.

  numbers  64 turns at once in one session, one of two Servers is stopped
  update   1.6.0 beside two new Servers, then the conversion (about 13 minutes)
  removal  removed turns over REST, gRPC and MCP, a hold, backup and restore
  locks    locks and times with no, 12, 60 and 366 ranges
  size     conversion and removal of a large table under load

`all` leaves out locks and size. Name these when you want them. `update` and
`size` need --old-server. retention_clock.py has the removal with real times.
"""

import base64
import http.client
import json
import re
import subprocess
import threading
import time
from datetime import datetime, timedelta, timezone

from common import (
    Load, Session, bounds_of, by_name, main, millis, need, together, until, world,
)

DAY = timedelta(days=1)
READY = "munarium_session_ranges_ready"
REMOVED = "session-turns-removed"
AWAY = "while this run had stopped the Server: "
# 'divided', or the application_name of the connection that validates, or nothing.
STATE = (
    "SELECT CASE WHEN relkind = 'p' THEN 'divided' ELSE (SELECT application_name FROM pg_stat_activity"
    " WHERE datname = current_database() AND state = 'active'"
    " AND query LIKE 'ALTER TABLE session_turns VALIDATE%' LIMIT 1) END"
    " FROM pg_class WHERE oid = 'session_turns'::regclass;"
)
# The content of every turn, with its place. ctid and the table are left out, and
# empty columns, so that a column that an update adds changes nothing.
CONTENT = (
    "SELECT count(*), md5(string_agg(md5((SELECT jsonb_object_agg(key, value) FROM jsonb_each(to_jsonb(t))"
    " WHERE jsonb_typeof(value) <> 'null')::text), '' ORDER BY tenant_id, session_id, ordinal))"
    " FROM session_turns t"
)


def now():
    return datetime.now(timezone.utc)


def start_of(at):
    return f"ses-{int(at.timestamp() * 1000):012x}"


def ranges(database):
    """The name, lower and upper bound of each range, the oldest first."""
    found = database.rows(
        "SELECT c.relname, pg_get_expr(c.relpartbound, c.oid) FROM pg_inherits i"
        " JOIN pg_class c ON c.oid = i.inhrelid WHERE i.inhparent = 'session_turns'::regclass"
    )
    found = [(name, *(a or b for a, b in bounds_of(bound))) for name, bound in found]
    return sorted(found, key=lambda r: (r[2] == "MAXVALUE", r[2]))


def divided(database):
    return database.value("SELECT relkind FROM pg_class WHERE oid = 'session_turns'::regclass") == "p"


def into_the_past(database, sessions, cuts):
    """Gives each of `sessions` another start time, and divides the first range at
    `cuts`. So a range that is over exists without waiting for it. Returns the
    new IDs. No Server may run meanwhile."""
    new = {old: start_of(at) + old[16:] for old, at in sessions.items()}
    first, _, end = ranges(database)[0]
    need(first == "session_turns_first", f"the first range is {first}")
    cuts = [start_of(c) for c in sorted(cuts)]
    steps = ["BEGIN"]
    for old, at in sessions.items():
        time_of = f"'{at.isoformat()}'::timestamptz"
        steps += [
            f"UPDATE sessions SET id = '{new[old]}', created_at = {time_of}, last_turn_at = {time_of} WHERE id = '{old}'",
            f"UPDATE session_turns SET session_id = '{new[old]}' WHERE session_id = '{old}'",
        ]
    steps.append("ALTER TABLE session_turns DETACH PARTITION session_turns_first")
    for low, high in zip(cuts, [*cuts[1:], end]):
        name = "session_turns_" + low.removeprefix("ses-")
        steps.append(f"CREATE TABLE {name} PARTITION OF session_turns FOR VALUES FROM ('{low}') TO ('{high}')")
    steps += [
        f"WITH moved AS (DELETE FROM session_turns_first WHERE session_id >= '{cuts[0]}' RETURNING *)"
        " INSERT INTO session_turns SELECT * FROM moved",
        f"ALTER TABLE session_turns ATTACH PARTITION session_turns_first FOR VALUES FROM (MINVALUE) TO ('{cuts[0]}')",
        "COMMIT",
        "ANALYZE session_turns",
    ]
    database.sql(";\n".join(steps) + ";")
    return [new[old] for old in sessions]


def ready(server, seconds=120):
    until(seconds, "the ranges", lambda: server.metric(READY) == 1, every=0.5)


def refused_turn(answer):
    return None if answer.status == 200 else repr(answer)


def numbers(args, report, stack):
    """Every answered turn has its own number, and no number is missing."""
    here = world(args, stack)
    a = here.server(args.server, "a")
    b = here.server(args.server, "b")
    a.corpus()
    ready(a)
    session = a.session()
    stopped, again = threading.Event(), threading.Event()
    answered, lost = [], []

    def turn(number):
        def act():
            server = (a, b)[number % 2]
            if number == 24:
                # In the middle of the others, and without an orderly stop.
                b.kill()
                stopped.set()
                b.start()
                again.set()
            query = f"Which tree stands in row {number % 3}?"
            try:
                answer = server.turn(session, query)
            except (OSError, http.client.HTTPException):
                # Nobody knows whether this turn was stored. The next one is new.
                lost.append(number)
                need(again.wait(120), "the Server did not start again")
                answer = server.turn(session, query)
            if answer.status == 200:
                answered.append(answer.body["ordinal"])
            return answer

        return act

    results = together([turn(n) for n in range(64)], workers=16)
    others = [r for r in results if isinstance(r, Exception) or r.status != 200]
    report.check("the Server was stopped while turns were written", stopped.is_set())
    report.check("all 64 turns were answered in the end", not others and len(answered) == 64, others[:3])
    report.check("every answered turn has its own number", len(set(answered)) == len(answered), sorted(answered))
    stored = [int(r[0]) for r in here.database.rows(f"SELECT ordinal FROM session_turns WHERE session_id = '{session}' ORDER BY 1")]
    report.check("the stored numbers have no gap", stored == list(range(1, len(stored) + 1)), stored)
    report.check("every answered turn is stored", set(answered) <= set(stored), sorted(set(answered) - set(stored)))
    shown = [t["ordinal"] for t in a.turns(session).body["turns"]]
    report.check("the transcript shows them in order", shown == stored, shown)
    report.measure("turns", {"answered": len(answered), "stored": len(stored), "connection_lost": len(lost)})
    after = b.turn(session)
    report.check("the next turn gets the next number", after.status == 200 and after.body["ordinal"] == len(stored) + 1, after)


def update(args, report, stack):
    """The conversion waits for the last 1.6.0 Server and changes no turn."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    old.corpus()
    sessions = [old.session() for _ in range(3)]
    for session in sessions:
        for row in range(4):
            need(old.turn(session, f"Which tree stands in row {row}?").status == 200, "a turn in 1.6.0")
    of_old = f"{CONTENT} WHERE ordinal <= 4 AND session_id = ANY('{{{','.join(sessions)}}}')"
    before = data.value(of_old)
    a = here.server(args.server, "a")
    b = here.server(args.server, "b")
    report.check("the new Servers leave the turns as they were", data.value(of_old) == before, data.value(of_old))

    servers = [a, b, old]
    opened = {}

    def turn(number):
        server = servers[number % len(servers)]
        session = opened.get(number) or sessions[number % 3]
        answer = server.turn(session)
        if number >= 3 and number not in opened:
            opened[number] = server.session()
        return refused_turn(answer)

    with Load(turn, threads=6, pause=0.2) as load:
        time.sleep(60)
        report.check("with 1.6.0 beside them nothing is converted", not divided(data))
    report.check("no turn failed in the three Servers", not load.failures, load.failures[:3])
    servers.remove(old)
    code = old.stop()
    gone = time.monotonic()
    report.check("1.6.0 ended in order", code == 0, code)
    with Load(turn, threads=6, pause=0.5) as load:
        until(900, "the conversion", lambda: divided(data), every=1)
        waited = time.monotonic() - gone
        ready(a, 700)
    report.measure("seconds_from_the_stop_to_the_conversion", round(waited))
    report.check("it came at least ten minutes after 1.6.0 had gone", waited >= 600, waited)
    report.check("no turn failed during the conversion", not load.failures, load.failures[:3])
    report.measure("turns_during_the_wait_and_conversion_ms", load.figures())
    report.check("the turns from 1.6.0 are the same", data.value(of_old) == before, data.value(of_old))
    gaps = data.value(
        "SELECT count(*) FROM (SELECT session_id FROM session_turns GROUP BY tenant_id, session_id"
        " HAVING max(ordinal) <> count(*) OR min(ordinal) <> 1) g"
    )
    report.check("the numbers of every session go on without a gap", gaps == "0", gaps)
    shown = [t["ordinal"] for t in b.turns(sessions[0]).body["turns"]]
    report.check("a session from 1.6.0 reads in order", len(shown) > 4 and shown == sorted(shown), shown)

    a.stop(), b.stop()
    whole = data.value(CONTENT)
    data.dump(args.work / "after.dump")
    copy = data.restored(args.work / "after.dump")
    stack.callback(copy.drop)
    report.check("a restored backup has the same turns", copy.value(CONTENT) == whole, copy.value(CONTENT))
    report.check("and the same ranges", ranges(copy) == ranges(data), ranges(copy))
    there = world(args, stack, copy)
    c = there.server(args.server, "restored")
    answer = c.turn(sessions[0])
    report.check("a session from 1.6.0 goes on after the restore", answer.status == 200 and answer.body["ordinal"] == len(shown) + 1, answer)


def grpc_read(server, session):
    """GetSession over gRPC with curl. Returns the headers, and the details of a
    failure as readable text."""

    def field(number, data):
        return bytes([number << 3 | 2, len(data)]) + data

    message = field(1, field(1, b"id") + field(2, session.encode()))
    done = subprocess.run(
        [
            *("curl", "-sS", "--http2-prior-knowledge", "-D", "-", "-o", "/dev/null"),
            *("-H", "content-type: application/grpc", "-H", "te: trailers", "-H", "munarium-uid: checker"),
            *("-H", "@-", "--data-binary", "@" + str(server.world.work / "request.bin")),
            f"http://127.0.0.1:{server.grpc}/mmp.v1.ServerApiService/GetSession",
        ],
        input=f"authorization: Bearer {server.world.rw}\n".encode(),
        capture_output=True,
    ) if (server.world.work / "request.bin").write_bytes(b"\0" + len(message).to_bytes(4, "big") + message) else None
    need(done.returncode == 0, f"curl: {done.stderr.decode()[-300:]}")
    seen = done.stdout.decode(errors="replace")
    details = re.search(r"grpc-status-details-bin: (\S+)", seen)
    return seen + (base64.b64decode(details[1] + "==").decode(errors="replace") if details else "")


def mcp_read(server, token, session):
    call = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "get_session", "arguments": {"session_id": session}}}
    more = {"Accept": "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25"}
    return server.call("POST", "/mcp", call, token=token, headers=more)


def look_now(data, servers):
    """Lets a day of waiting pass in the log of the removals, and starts the
    Servers again, because they look at their start and then every ten minutes."""
    data.sql("UPDATE session_range_removals SET ready_since = ready_since - interval '25 hours' WHERE removed_at IS NULL")
    for server in servers:
        server.stop()
        server.start()


def removal(args, report, stack):
    """What is left of a session whose turns are gone, and what a hold keeps."""
    report.note("The start times of two sessions and one day of waiting were set back with SQL. retention_clock.py waits for them.")
    here = world(args, stack, MUNARIUM_SESSION_TURN_RANGE="day", MUNARIUM_MCP="enabled")
    data = here.database
    a = here.server(args.server, "a")
    a.corpus()
    ready(a)
    made = [a.session() for _ in range(3)]
    for session in made:
        for row in range(3):
            need(a.turn(session, f"Which tree stands in row {row}?").status == 200, "a turn")
    for session in made[:2]:
        a.good("POST", f"/v1/sessions/{session}/close", {})
    a.stop()
    today = now().replace(hour=0, minute=0, second=0, microsecond=0)
    gone, held = into_the_past(
        data, {made[0]: today - 9.5 * DAY, made[1]: today - 5.5 * DAY}, [today - 8 * DAY, today - 4 * DAY, today - 3 * DAY]
    )
    of_held = f"session_turns_{start_of(today - 8 * DAY).removeprefix('ses-')}"
    a.start()
    flagged = a.call("POST", "/v1/answer-feedback", {"session_id": gone, "ordinal": 1, "category": "outdated", "note": "a note"})
    need(flagged.status == 200, f"the feedback answered {flagged}")
    transcripts = {s: a.turns(s).body["turns"] for s in (gone, held, made[2])}
    data.dump(args.work / "before.dump")

    def hold(server, action, session):
        body = {"session_id": session, "action": action, "reason": "release check"}
        return server.call("POST", "/v1/session-holds", body, token=server.world.manager)

    report.check("a hold is set", hold(a, "set", held).status == 200)

    retention = {"MUNARIUM_SESSION_RETENTION_DAYS": "1"}
    a.env.update(retention)
    a.stop()
    a.start()
    until(60, "the first look", lambda: data.value("SELECT count(*) FROM session_range_removals") != "0")
    time.sleep(2)
    names = [r[0] for r in ranges(data)]
    report.check("nothing goes at the first look", "session_turns_first" in names, names)
    look_now(data, [a])
    until(60, "the removal", lambda: "session_turns_first" not in [r[0] for r in ranges(data)])
    until(30, "the end of the old table", lambda: data.value("SELECT to_regclass('session_turns_first') IS NULL") == "t")
    names = [r[0] for r in ranges(data)]
    report.check("the range with the hold stays", of_held in names, names)
    report.check(
        "the log names the session that keeps it",
        any("a session keeps its range of turns" in line and held in line and "hold" in line for line in a.log().splitlines()),
        a.log()[-500:],
    )

    answer = a.turns(gone)
    report.check("REST: the session has no turns any more", (answer.status, answer.slug) == (410, REMOVED), answer)
    answer = a.call("GET", f"/v1/audit/sessions/{gone}/turns/1", token=here.manager)
    report.check("the trace of a turn says so too", (answer.status, answer.slug) == (410, REMOVED), answer)
    answer = a.turn(gone)
    report.check("it takes no new turn", answer.status not in (200, 500), answer)
    seen = grpc_read(a, gone)
    report.check("gRPC: the same problem", "grpc-status: 9" in seen and REMOVED in seen, seen[:900])
    seen = grpc_read(a, held)
    report.check("gRPC reads the other session", "grpc-status: 0" in seen, seen[-500:])
    # MCP wants a token that covers the level of the session.
    level = int(data.value(f"SELECT access_level FROM sessions WHERE id = '{held}'"))
    grant = a.good("POST", "/v1/access-tokens", {"uid": "checker", "access_level": level, "scopes": ["query", "mcp"], "ttl_secs": 600}, token=here.manager)
    answer = mcp_read(a, grant["token"], gone)
    report.check("MCP: the same problem", answer.status == 200 and REMOVED in json.dumps(answer.body), answer)
    answer = mcp_read(a, grant["token"], held)
    report.check("MCP reads the other session", answer.status == 200 and answer.body.get("result", {}).get("isError") is False, answer)
    listed = a.call("GET", "/v1/answer-feedback", token=here.manager)
    if listed.status != 200:
        listed = a.call("GET", "/v1/answer-feedback")
    report.check("the feedback on a removed turn is listed", listed.status == 200 and str(flagged.body["id"]) in json.dumps(listed.body), listed)
    answer = hold(a, "set", gone)
    report.check("a hold on it is refused", answer.status == 410 and answer.slug == REMOVED, answer)
    for session in (held, made[2]):
        report.check("the other sessions read as before", a.turns(session).body["turns"] == transcripts[session])

    # Back to the backup, as the guide says: first the holds, then the retention.
    a.stop()
    copy = data.restored(args.work / "before.dump")
    stack.callback(copy.drop)
    there = world(args, stack, copy, MUNARIUM_SESSION_TURN_RANGE="day")
    c = there.server(args.server, "restored")
    report.check("after the restore the turns are back", c.turns(gone).body.get("turns") == transcripts[gone])
    report.check("the hold is not", copy.value("SELECT count(*) FROM session_holds") == "0")
    report.check("it is set again", hold(c, "set", held).status == 200)
    c.env.update(retention)
    c.stop()
    c.start()
    until(60, "the first look", lambda: copy.value("SELECT count(*) FROM session_range_removals") != "0")
    time.sleep(2)
    look_now(copy, [c])
    until(60, "the removal", lambda: "session_turns_first" not in [r[0] for r in ranges(copy)])
    report.check("with the retention on, the held range stays again", of_held in [r[0] for r in ranges(copy)], ranges(copy))
    report.check("and its session reads as before", c.turns(held).body["turns"] == transcripts[held])


def fill(data, sessions, turns, size, first, last):
    """Synthetic closed sessions between two times, each with `turns` turns whose
    passages have about `size` bytes that do not compress well."""
    data.sql(
        f"""
        INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level, state, created_at, last_turn_at)
        SELECT 'example', 'ses-' || lpad(to_hex((extract(epoch FROM at) * 1000)::bigint), 12, '0') || '7' || substr(md5('{first}' || n), 1, 19),
               'u' || n % 50, 'orchard@1', 0, 'closed', at, at
          FROM generate_series(1, {sessions}) n,
               LATERAL (SELECT '{first.isoformat()}'::timestamptz
                             + n * ('{last.isoformat()}'::timestamptz - '{first.isoformat()}'::timestamptz) / {sessions + 1} AS at) t;
        INSERT INTO session_turns (tenant_id, session_id, ordinal, uid, query, collections_searched, hits, envelope, created_at)
        SELECT tenant_id, id, o, uid, 'Which tree stands in row 1?', '{{orchard}}',
               jsonb_build_array(jsonb_build_object('text', (SELECT string_agg(md5(id || o || i), '') FROM generate_series(1, {max(1, size // 32)}) i))),
               '[]', created_at
          FROM sessions, generate_series(1, {turns}) o
         WHERE runbook_ref = 'orchard@1' AND id BETWEEN '{start_of(first)}' AND '{start_of(last)}';
        ANALYZE session_turns;
        """
    )


STATEMENTS = {
    "number of the next turn": (
        "text, text", "SELECT max(ordinal) FROM session_turns WHERE tenant_id = $1 AND session_id = $2", "'example', '{session}'"),
    "one transcript": (
        "text, text, int",
        "SELECT ordinal, query, hits, envelope FROM session_turns WHERE tenant_id = $1 AND session_id = $2 AND ordinal > $3 ORDER BY ordinal",
        "'example', '{session}', 0"),
    "turns of 30 days": (
        "text, timestamptz",
        "SELECT count(*), count(DISTINCT session_id) FROM session_turns WHERE tenant_id = $1 AND created_at >= $2",
        "'example', now() - interval '30 days'"),
}


@by_name
def locks(args, report, stack):
    """What a statement locks, and how long requests take, by number of ranges."""
    report.note("The statements have the conditions of those in session_turns.rs. The times are those of whole REST requests on this machine.")
    here = world(args, stack)
    data = here.database
    a = here.server(args.server, "a")
    a.corpus()
    ready(a)
    a.stop()
    # The table as before the conversion. The extra index keeps it so. LIKE
    # copies no trigger, and the conversion needs the one of Server.
    trigger = data.value("SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE tgrelid = 'session_turns'::regclass AND NOT tgisinternal")
    data.sql(
        "CREATE TABLE whole (LIKE session_turns INCLUDING ALL); DROP TABLE session_turns CASCADE;"
        f"ALTER TABLE whole RENAME TO session_turns; {trigger}; CREATE INDEX kept_whole ON session_turns (created_at)"
    )
    today = now().replace(hour=0, minute=0, second=0, microsecond=0)
    fill(data, args.sessions, 5, 2000, today - 365 * DAY, today - DAY)
    figures = {}
    for count in (0, 12, 60, 366):
        if count:
            if not divided(data):
                data.sql("DROP INDEX kept_whole")
                a.start()
                ready(a)
                a.stop()
            else:
                # One first range again, so that it can be divided anew.
                low = ranges(data)[-2][2]
                data.sql(
                    "BEGIN; CREATE TABLE every (LIKE session_turns INCLUDING ALL); INSERT INTO every SELECT * FROM session_turns;"
                    + "".join(f"DROP TABLE {r[0]};" for r in ranges(data)[:-1])
                    + f"ALTER TABLE every RENAME TO session_turns_first; ALTER TABLE session_turns ATTACH PARTITION session_turns_first FOR VALUES FROM (MINVALUE) TO ('{low}'); COMMIT"
                )
            # The first and the last range are two of them.
            days = [round(365 * n / (count - 1)) for n in range(1, count - 1)]
            into_the_past(data, {}, [today - (366 - d) * DAY for d in sorted(set(days))])
            need(len(ranges(data)) == count, f"{len(ranges(data))} ranges and not {count}")
        newest = data.value("SELECT max(session_id) FROM session_turns")
        row = figures[count] = {}
        for mode in ("force_generic_plan", "force_custom_plan"):
            row[mode] = {}
            for what, (types, statement, values) in STATEMENTS.items():
                session = Session(data.url())
                try:
                    session.run(f"SET plan_cache_mode = {mode}; PREPARE s ({types}) AS {statement};")
                    run = f"EXECUTE s ({values.format(session=newest)});"
                    session.run(run)
                    plan = session.run("EXPLAIN (ANALYZE, FORMAT JSON) " + run)
                    text = session.run(
                        "BEGIN; \\o /dev/null\n" + run + "\n\\o\n"
                        "SELECT count(*), count(*) FILTER (WHERE fastpath), (SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid()"
                        " AND relation = 'session_turns'::regclass) FROM pg_locks WHERE pid = pg_backend_pid() AND locktype = 'relation';"
                        " COMMIT;"
                    )
                    held, fast, _ = text.splitlines()[-1].split("|")
                    plan = json.loads(plan)[0]
                    row[mode][what] = {
                        "relation_locks": int(held), "fastpath": int(fast),
                        "planning_ms": plan["Planning Time"], "execution_ms": plan["Execution Time"],
                    }
                finally:
                    session.close()
            data.sql(f"ALTER DATABASE {data.name} SET plan_cache_mode = {mode}")
            a.start()
            session = a.session()
            times = {"turn": [], "transcript": [], "usage report": []}
            for n in range(220):
                answer = a.turn(session)
                need(answer.status == 200, f"a turn answered {answer}")
                if n >= 20:
                    times["turn"].append(answer.seconds)
                if n % 40 == 39:
                    session = a.session()
            for n in range(220):
                answer = a.turns(newest, uid="operator")
                need(answer.status == 200, f"a transcript answered {answer}")
                times["transcript"].append(answer.seconds)
            for n in range(10):
                answer = a.call("GET", "/v1/reports/usage?group_by=uid", token=here.manager)
                need(answer.status == 200, f"the report answered {answer}")
                times["usage report"].append(answer.seconds)
            row[mode]["requests_ms"] = {k: millis(v) for k, v in times.items()}
            a.stop()
        report.measure(f"{count} ranges", row)
    for mode in ("force_generic_plan", "force_custom_plan"):
        before, after = (figures[n][mode]["requests_ms"]["turn"]["median"] for n in (0, 12))
        report.check(
            f"{mode}: with 12 ranges a turn takes at most {args.margin} percent longer than before the conversion",
            after <= before * (1 + args.margin / 100), f"{after} ms, before {before} ms")
    one = figures[366]["force_custom_plan"]["one transcript"]["relation_locks"]
    every = figures[366]["force_generic_plan"]["one transcript"]["relation_locks"]
    report.check("a custom plan locks one range", one <= 6, one)
    report.measure("locks of a generic plan with 366 ranges", every)


@by_name
def size(args, report, stack):
    """The conversion and then a removal on a table of --gigabytes, under load."""
    need(args.old_server, "this case needs --old-server")
    here = world(args, stack)
    data = here.database
    old = here.server(args.old_server, "old")
    old.corpus()
    # Opened before the times are taken, so that a time is that of one turn.
    opened = {n: old.session(uid=f"w{n}") for n in range(8)}
    old.stop()
    today = now().replace(hour=0, minute=0, second=0, microsecond=0)
    # A turn has about 8 kB, and a session ten of them. In parts, so that the log
    # of changes does not grow in one transaction.
    parts = max(1, round(args.gigabytes * 4))
    for part in range(parts):
        fill(data, 3200, 10, 8000, today - timedelta(days=700 - 600 * part / parts), today - timedelta(days=700 - 600 * (part + 1) / parts))
    before = data.value("SELECT count(*) FROM session_turns")
    report.measure("table_bytes", int(data.value("SELECT pg_total_relation_size('session_turns')")))
    report.note("The heartbeat of 1.6.0 was deleted while turns were written, so that the conversion did not wait ten minutes. The case update waits.")
    data.sql("CHECKPOINT")
    # With the heartbeat of 1.6.0 the Servers leave the table alone and look again every 30 seconds.
    a, b = (
        here.server(args.server, name, MUNARIUM_SESSION_TURN_RANGE="day", MUNARIUM_DATABASE_URL=f"{data.url()}?application_name={name}")
        for name in "ab"
    )
    # A Server that this run stops, when it was stopped and when it was back.
    # For a request that failed, and for the slowest turns: when and on which Server.
    away, times = [], []

    def sent(server, request, kept=None):
        """None, or what was wrong. Marked if the Server was away by our hand."""
        start = time.monotonic()
        try:
            answer = request(server)
            wrong = refused_turn(answer)
            gone = wrong is not None and "draining" in wrong
        except (OSError, http.client.HTTPException) as error:
            wrong, gone = f"{type(error).__name__}: {error}", True
        end = time.monotonic()
        if wrong is None:
            if kept is not None:
                kept.append((end - start, start, server.name))
            return None
        if gone and away and server is away[0] and end >= away[1] and (len(away) == 2 or start < away[2]):
            return AWAY + wrong
        return f"{server.name}: {wrong}"

    def turn(number):
        return sent((a, b)[number % 2], lambda s: s.turn(opened[number], uid=f"w{number}"), times)

    def usage(_):
        server = b if away and away[0] is a and len(away) == 2 else a
        return sent(server, lambda s: s.call("GET", "/v1/reports/usage?group_by=uid", token=here.manager, timeout=900))

    def restart(server, stop):
        away[:] = [server, time.monotonic()]
        stop()
        server.start()
        away.append(time.monotonic())

    def slowest(since):
        return [
            {"ms": round(took * 1000), "after_seconds": round(start - since, 2), "server": name}
            for took, start, name in sorted(times, reverse=True)[:5]
        ]

    # One connection that stays, because a small table is validated in less time
    # than a new psql needs to start.
    watch = Session(data.url())
    stack.callback(watch.close)
    interrupted = False
    with Load(usage, pause=1) as reports, Load(turn, threads=8, pause=0.05) as load:
        time.sleep(5)
        report.check("beside the heartbeat of 1.6.0 nothing is converted", not divided(data))
        data.sql("DELETE FROM server_replica_heartbeats WHERE NOT capabilities @> ARRAY['session-ranges']")
        began = time.monotonic()
        seen = until(300, "the validation or its end", lambda: watch.run(STATE), every=0.001)
        if seen != "divided":
            victim = {"a": a, "b": b}[seen]

            def stop():
                nonlocal interrupted
                victim.kill()
                interrupted = not divided(data)

            restart(victim, stop)
        until(6 * 3600, "the conversion", lambda: divided(data), every=0.5)
        report.measure("seconds_to_the_conversion", round(time.monotonic() - began, 1))
        until(6 * 3600, "the ranges", lambda: 1 in (a.metric(READY), b.metric(READY)), every=0.5)
        time.sleep(10)
    report.check("the Server was stopped during the validation", interrupted, "the table is too small; use more --gigabytes")
    slow = args.slack / 1000
    failures = load.failures + reports.failures
    others = [f for f in failures if not f.startswith(AWAY)]
    report.measure("turns_during_the_conversion_ms", load.figures())
    report.measure("slowest_turns_during_the_conversion", slowest(began))
    report.measure("usage_reports_during_the_conversion_ms", reports.figures())
    report.measure("requests_to_the_stopped_server_while_it_was_away", len(failures) - len(others))
    report.check("no turn and no report was refused", not others, others[:3])
    report.check(f"no turn took {args.slack} ms longer than the median", max(load.seconds) <= load.figures()["median"] / 1000 + slow, load.figures())
    after = int(data.value("SELECT count(*) FROM session_turns"))
    report.check("no stored turn is missing", after >= int(before) + len(load.seconds), (before, after, len(load.seconds)))

    for server in (a, b):
        server.stop()
    into_the_past(data, {}, [today - 90 * DAY])
    going = int(data.value("SELECT pg_total_relation_size('session_turns_first')"))
    report.measure("bytes_of_the_range_that_goes", going)
    for server in (a, b):
        server.env["MUNARIUM_SESSION_RETENTION_DAYS"] = "30"
        server.start()
    until(300, "the first look", lambda: data.value("SELECT count(*) FROM session_range_removals") != "0")
    database_before = int(data.value("SELECT pg_database_size(current_database())"))
    data.sql("UPDATE session_range_removals SET ready_since = ready_since - interval '25 hours'")
    opened = {n: (a, b)[n % 2].session(uid=f"w{n}") for n in range(8)}
    away.clear()
    times.clear()
    began = time.monotonic()
    with Load(turn, threads=8, pause=0.05) as load:
        time.sleep(5)
        restart(b, b.stop)
        gone = "SELECT to_regclass('session_turns_first') IS NULL"
        until(700, "the removal", lambda: data.value(gone) == "t")
        time.sleep(5)
    # Requests to b fail while it starts again. They are not about the removal,
    # and no other failure is left out.
    others = [f for f in load.failures if not f.startswith(AWAY)]
    report.measure("turns_during_the_removal_ms", load.figures())
    report.measure("slowest_turns_during_the_removal", slowest(began))
    report.measure("requests_to_b_while_it_started_again", len(load.failures) - len(others))
    report.check("no turn was refused for the removal", not others, others[:3])
    report.check(f"no turn took {args.slack} ms longer than the median", max(load.seconds) <= load.figures()["median"] / 1000 + slow, load.figures())
    freed = database_before - int(data.value("SELECT pg_database_size(current_database())"))
    report.check("the space is free", freed >= going * 0.9, (freed, going))


def options(parser):
    parser.add_argument("--gigabytes", type=float, default=1, help="size of the table in the case size (1)")
    parser.add_argument("--sessions", type=int, default=7320, help="sessions of a year in the case locks (7320)")
    parser.add_argument("--slack", type=int, default=1000, help="milliseconds that one turn may wait in the case size (1000)")
    parser.add_argument("--margin", type=int, default=10, help="percent in the case locks (10)")


if __name__ == "__main__":
    main(__doc__, {f.__name__: f for f in (numbers, update, removal, locks, size)}, options)
