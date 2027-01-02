# SPDX-License-Identifier: Apache-2.0
"""The removal of old session turns with real times: two Servers, a retention of
one day, daily ranges, and one turn a minute.

The range of the day of the start goes two days after its end, and its end is the
second midnight UTC after the start. So a run takes 72 hours if it begins shortly
before midnight UTC, and up to 96 hours otherwise.

CHECK_POSTGRES_URL names a PostgreSQL 16 with pgvector that stays for this time.
Run the same command again after an interruption. It goes on with the same
database, and the receipt says how long it stood still. Only the end of the run
removes the database.
"""

import argparse
import contextlib
import http.client
import json
import os
import sys
import time
from datetime import datetime, timedelta, timezone
from pathlib import Path

from common import Database, Report, Stopped, World, admin, digest, need, until
from turn_ranges import DAY, READY, REMOVED, into_the_past, now, ranges, ready, start_of

EVERY = 60
# Server looks at the ranges every ten minutes, and this run once a minute.
LATE = timedelta(minutes=30)
# With a retention of one day Server ends idle sessions once an hour.
IDLE_LATE = timedelta(minutes=75)
# The last turn of the first day can come some minutes after its end, and a look
# of Server that finds a lock taken leaves the range for ten more minutes.
TODAY_LATE = timedelta(minutes=45)
SETTINGS = {"MUNARIUM_SESSION_TURN_RANGE": "day", "MUNARIUM_SESSION_RETENTION_DAYS": "1"}


def read(text):
    return datetime.fromisoformat(text)


def save(file, state):
    """All or nothing, because the run can end at any moment."""
    part = file.with_suffix(".part")
    with open(os.open(part, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w", encoding="utf-8") as out:
        json.dump(state, out, indent=1)
        out.flush()
        os.fsync(out.fileno())
    os.replace(part, file)


def begin(args, file):
    """Makes the fixture: a session with a hold and an ended one in ranges that
    are over, and an open one that stays idle in the range of today."""
    data = Database(args.admin)
    print(f"database {data.name}", flush=True)
    here = World(data, args.work, **SETTINGS)
    a = here.server(args.server, "a")
    try:
        a.corpus()
        ready(a)
        made = [a.session() for _ in range(3)]
        for session in made:
            need(a.turn(session).status == 200, "a turn")
        began = now()
        for session in made[:2]:
            a.good("POST", f"/v1/sessions/{session}/close", {})
        need(a.stop() == 0, "the Server did not stop in order")
    finally:
        here.stop()
    today = began.replace(hour=0, minute=0, second=0, microsecond=0)
    cuts = [today - 8 * DAY, today - 4 * DAY]
    held, early = into_the_past(data, {made[0]: today - 9.5 * DAY, made[1]: today - 5.5 * DAY}, cuts)
    # Before the first look of a Server, or the day of waiting would begin with it.
    data.sql(f"INSERT INTO session_holds (tenant_id, session_id, reason, set_by) VALUES ('example', '{held}', 'release check', 'checker')")
    natural, _, bound = ranges(data)[2]
    state = {
        "database": data.name,
        "secrets": {"rw": here.rw, "manager": here.manager, "settings": here.settings["MUNARIUM_TOKEN_SECRET"]},
        "server_sha256": digest(args.server),
        "revision": args.revision,
        "postgres": data.value("SHOW server_version"),
        "sessions": {"held": held, "early": early, "idle": made[2]},
        "ranges": {
            "held": "session_turns_first",
            "early": "session_turns_" + start_of(cuts[0]).removeprefix("ses-"),
            "today": natural,
        },
        # The time of its last turn, as Server stored it.
        "idle_since": data.json(f"SELECT coalesce(last_turn_at, created_at) AS at FROM sessions WHERE id = '{made[2]}'")[0]["at"],
        "began": None,
        "today_ends": datetime.fromtimestamp(int(bound.removeprefix("ses-")[:12], 16) / 1000, timezone.utc).isoformat(),
        "gone": {},
        "still": [],
        "last": None,
        "turns": 0,
        "refused": [],
        "not_ready": [],
        "minute": 0,
        "current": None,
    }
    save(file, state)
    return state


def servers_of(args, state):
    data = Database(args.admin, state["database"], create=False)
    here = World(data, args.work, **SETTINGS)
    here.rw, here.manager = state["secrets"]["rw"], state["secrets"]["manager"]
    here.settings["MUNARIUM_TOKEN_SECRET"] = state["secrets"]["settings"]
    here.settings["MUNARIUM_STATIC_TOKENS"] = f"{here.rw}:example:rw,{here.manager}:example:mgmt"
    return data, here


def look(state, data):
    """Notes at what time something was first seen to be gone."""
    there = [r[0] for r in ranges(data)]
    for name, table in state["ranges"].items():
        if table not in there:
            state["gone"].setdefault(name, now().isoformat())
    if data.value(f"SELECT state FROM sessions WHERE id = '{state['sessions']['idle']}'") != "open":
        state["gone"].setdefault("idle", now().isoformat())
    return there


def step(state, servers):
    """One turn, each time through the other Server. A session has five."""
    server = servers[state["minute"] % 2]
    try:
        if state["current"] is None or state["minute"] % 5 == 0:
            if state["current"]:
                server.good("POST", f"/v1/sessions/{state['current']}/close", {})
            state["current"] = None
            state["current"] = server.session()
        answer = server.turn(state["current"])
        if answer.status == 200:
            state["turns"] += 1
        else:
            state["refused"].append(f"{now().isoformat()} {answer}")
    except (OSError, http.client.HTTPException, Stopped) as error:
        state["refused"].append(f"{now().isoformat()} {error}")


def run(args, file, state):
    data, here = servers_of(args, state)
    try:
        # After a restart of the machine PostgreSQL can need a while.
        def answers():
            with contextlib.suppress(Stopped):
                return data.value("SELECT 1") == "1"

        until(900, "PostgreSQL", answers, every=5)
        servers = [here.server(args.server, name) for name in "ab"]
        state["began"] = state["began"] or now().isoformat()
        if state["last"]:
            state["still"].append([state["last"], now().isoformat()])
        end = read(state["today_ends"]) + 2 * DAY + timedelta(hours=1)
        while now() < end + still(state, read(state["today_ends"]), end) and "today" not in state["gone"]:
            began = time.monotonic()
            for server in servers:
                if not server.running():
                    state["refused"].append(f"{now().isoformat()} {server.name} ended by itself: {server.log()[-500:]}")
                    server.start()
            step(state, servers)
            there = look(state, data)
            if state["minute"] % 15 == 3 and 1 not in [s.metric(READY) for s in servers]:
                state["not_ready"].append(now().isoformat())
            if state["last"] and (now() - read(state["last"])).total_seconds() > 5 * EVERY:
                # The machine or the container was paused, and the processes live.
                state["still"].append([state["last"], now().isoformat()])
            state["last"] = now().isoformat()
            if state["minute"] % 60 == 0:
                print(json.dumps({k: state[k] for k in ("last", "turns", "gone", "still")} | {"refused": len(state["refused"]), "ranges": there}), flush=True)
            state["minute"] += 1
            save(file, state)
            time.sleep(max(0, EVERY - (time.monotonic() - began)))
        return results(args, state, data, servers)
    finally:
        here.stop()


def still(state, since, to):
    """How long the run stood still between two times."""
    spans = [(max(read(a), since), min(read(b), to)) for a, b in state["still"]]
    return sum((b - a for a, b in spans if b > a), timedelta())


def results(args, state, data, servers):
    report = Report("retention of one day")

    def after(name, what, since, wait, late=LATE):
        since = read(since)
        seen = state["gone"].get(name)
        if not report.check(what + ": it came", seen is not None):
            return
        took = read(seen) - since
        report.measure(f"hours: {what}", round(took.total_seconds() / 3600, 2))
        report.check(what + ": not earlier", took >= wait, took)
        # Two looks can be late, and nothing happens while the run stands still.
        most = wait + late + still(state, since, read(seen))
        report.check(what + ": not much later", took <= most, f"{took}, at most {most}")

    after("early", "a range that could go at the start went after a day of waiting", state["began"], DAY)
    after("idle", "the idle open session ended after one day", state["idle_since"], DAY, IDLE_LATE)
    after("today", "the range of the first day went a day of retention and a day of waiting after its end", state["today_ends"], 2 * DAY, TODAY_LATE)
    there = [r[0] for r in ranges(data)]
    report.check("the range with the hold stays", state["ranges"]["held"] in there, there)
    held = state["sessions"]["held"]
    lines = [line for server in servers for line in server.log().splitlines()]
    report.check("the log names its session", any("a session keeps its range of turns" in line and held in line for line in lines))
    report.check("the next range was ready at every look", not state["not_ready"], state["not_ready"][:5])
    report.check("no turn was refused", not state["refused"], state["refused"][:5])
    a = servers[0]
    report.check("the held session still reads", a.turns(held).status == 200)
    for name in ("early", "idle"):
        answer = a.turns(state["sessions"][name])
        report.check(f"the {name} session says that its turns are removed", (answer.status, answer.slug) == (410, REMOVED), answer)
    gaps = data.value("SELECT count(*) FROM (SELECT FROM session_turns GROUP BY tenant_id, session_id HAVING max(ordinal) <> count(*)) g")
    report.check("no stored session misses a turn", gaps == "0", gaps)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--server", type=Path, required=True, help="munarium-server to check")
    parser.add_argument("--work", type=Path, required=True, help="directory for the state, the logs and the receipt")
    parser.add_argument("--revision", help="commit or tree of --server, for the receipt")
    args = parser.parse_args()
    args.admin = admin(parser)
    args.server = args.server.resolve(strict=True)
    args.work.mkdir(parents=True, exist_ok=True)
    args.work = args.work.resolve()
    receipt = args.work / "receipt.json"
    if receipt.exists():
        parser.error(f"{receipt} exists; the run is over")
    file = args.work / "state.json"
    state = json.loads(file.read_text(encoding="utf-8")) if file.exists() else begin(args, file)
    if state["server_sha256"] != digest(args.server):
        parser.error("the run began with another program")
    report = run(args, file, state)
    public = {k: v for k, v in state.items() if k not in ("secrets", "last", "minute", "current")}
    receipt.write_text(
        json.dumps({"tool": "retention_clock.py", "ended": now().isoformat(), **public, "result": report.result(), "checks": report.checks, "measured": report.measured}, indent=1),
        encoding="utf-8",
    )
    Database(args.admin, state["database"], create=False).drop()
    print(report.result())
    sys.exit(report.result() != "passed")


if __name__ == "__main__":
    main()
