# SPDX-License-Identifier: Apache-2.0
"""Appends to the ledger: the stored result, the checks by key, and the rates.

CHECK_POSTGRES_URL names a disposable PostgreSQL 16 with pgvector.

  ledger   one series of commands in 1.6.0 and here gives the same rows
  keyed    MUNARIUM_GATE_READS full, compare and keyed decide the same
  change   --servers Servers go from full to keyed and back, under load
  indexes  the build of the indexes is interrupted on --claims claims
  reads    time of fact reads by size of the lineage (--sizes)
  rates    sixteen writers on one and on sixteen lineages, with and without a
           network delay, and the cost of the indexes

`all` leaves out reads and rates. They measure, so nothing else should run on the
machine. With --goals the assumed targets of the two become checks.
"""

import itertools
import json
import time

from common import Lag, Load, by_name, main, millis, need, until, world
from facts import PARTS, checked, fill

INDEXES = "SELECT count(*) FROM pg_index WHERE indexrelid = ANY(ARRAY[to_regclass('claims_newest_of_key'), to_regclass('claims_newest_of_subject'), to_regclass('anchors_of_key')]) AND indisvalid"


def gates(server, kind):
    return server.metric(f'munarium_gate_reads_total{{read="{kind}"}}') or 0


def proposals(rounds):
    """Appends of every kind that the checks decide: new keys, the same value
    again, another value, a correction, anchors, and batches."""
    for n in range(rounds):
        yield "claim", {"key": f"new{n}", "value": "1"}
        yield "claim", {"key": f"new{n}", "value": "1"}
        yield "claim", {"key": f"new{n}", "value": "2"}
        yield "claim", {"key": f"new{n}", "value": "3", "supersedes": f"new{n}"}
        yield "claim", {"key": f"new{n}", "value": "4", "claim_type": "correction"}
        yield "anchor", {"key": f"fixed{n}", "value": "A"}
        yield "claim", {"key": f"fixed{n}", "value": "B"}
        yield "claim", {"key": f"fixed{n}", "value": "A"}
        yield "batch", [{"key": f"batch{n}-{m}", "value": str(m)} for m in range(3)] + [{"key": f"new{n}", "value": "9"}]
        yield "stale", {"key": f"stale{n}", "value": "1"}
        yield "claim", {"key": "k", "subject": f"s{n % 50}", "value": "other"}


def play(server, version, steps):
    """Runs the steps and returns the answers without generated IDs."""
    answers, newest = [], {}

    def body(given):
        given = {"claim_type": "fact", "subject": "orchard", **given}
        if "supersedes" in given:
            given["supersedes_id"] = newest[given.pop("supersedes")]
        return given

    def plain(answer):
        if answer.status != 200:
            return [answer.status, answer.slug]
        found = answer.body.get("claims") or [answer.body["claim"]] if "findings" in answer.body else []
        for claim in found:
            newest.setdefault(claim["key"], claim["id"])
        findings = [[f["rule_id"], f["severity"], f["message"]] for f in answer.body.get("findings", [])]
        return [200, [[c["key"], c["value"], c["status"], c["claim_type"]] for c in found], findings]

    path = f"/v1/versions/{version}"
    for kind, given in steps:
        if kind == "claim":
            answer = server.call("POST", path + "/claims", body(given))
        elif kind == "anchor":
            answer = server.call("POST", path + "/anchors", {"subject": "orchard", **given})
        elif kind == "batch":
            answer = server.call("POST", path + "/events", {"claims": [body(g) for g in given]})
        else:
            answer = server.call("POST", path + "/claims", {**body(given), "expected_head": 1})
        answers.append([kind, *plain(answer)])
    return answers


# The rows with the place of a claim instead of its ID.
ROWS = {
    "claims": """SELECT c.seq, c.version_id = '{root}' AS root, claim_type, subject, key, value, status, provenance, scope_path,
                        (SELECT s.seq FROM claims s WHERE s.tenant_id = c.tenant_id AND s.id = c.supersedes_id) AS replaces
                   FROM claims c WHERE c.version_id IN ('{root}', '{child}') ORDER BY c.seq""",
    "events": """SELECT seq, version_id = '{root}' AS root, event_type, body - 'id' - 'claim_id' - 'anchor_id' - 'promise_id' - 'supersedes_id' - 'created_at' - 'version_id' - 'observed_head' AS body
                   FROM ledger_events WHERE version_id IN ('{root}', '{child}') ORDER BY seq""",
    "findings": """SELECT seq, rule_id, severity, message, scope_path
                     FROM gate_findings WHERE version_id IN ('{root}', '{child}') ORDER BY seq, rule_id, message""",
    "promises": """SELECT seq, key, kind, fulfilled_seq FROM promises WHERE version_id IN ('{root}', '{child}') ORDER BY seq""",
}


def series(server, data):
    """The same commands on a root and then on its child. The root gets nothing
    more after that, because 1.6.0 numbers the two apart."""
    root = server.version()
    answers = play(server, root, proposals(6))
    path = f"/v1/versions/{root}"
    need(server.call("POST", path + "/promises", {"key": "p1", "kind": "task", "description": "d"}).status == 200, "a promise")
    answers += play(server, root, proposals(2))
    child = server.version(root)
    need(server.call("POST", f"/v1/versions/{child}/promises/p1/fulfill").status == 200, "a fulfilled promise")
    answers += play(server, child, proposals(4))
    return answers, {name: data.json(text.format(root=root, child=child)) for name, text in ROWS.items()}


def ledger(args, report, stack):
    """Claims, events, findings and numbers as 1.6.0 stores them."""
    need(args.old_server, "this case needs --old-server")
    found = {}
    for name, program in (("1.6.0", args.old_server), ("new", args.server)):
        here = world(args, stack)
        server = here.server(program, name)
        if name == "new":
            checked(server)
        found[name] = series(server, here.database)
        server.stop()
    (old, old_rows), (new, new_rows) = found["1.6.0"], found["new"]
    wrong = [(a, b) for a, b in zip(old, new) if a != b]
    report.check(f"{len(old)} answers are equal", not wrong and len(old) == len(new), json.dumps(wrong[:2]))
    for name, rows in old_rows.items():
        wrong = [(a, b) for a, b in zip(rows, new_rows[name]) if a != b]
        report.check(f"{len(rows)} rows of {name} are equal", not wrong and len(rows) == len(new_rows[name]), json.dumps(wrong[:2]))
    kinds = {f["rule_id"] for f in old_rows["findings"]}
    report.check("the series gives findings and refusals", kinds and any(a[1] == 409 for a in old), (kinds, old[9]))


def sizes(text):
    return [int(n) for n in text.split(",")]


def keyed(args, report, stack):
    """The three settings on copies of one lineage, for each size."""
    for size in args.sizes:
        answers, times = {}, {}
        for mode in ("full", "compare", "keyed"):
            here = world(args, stack, MUNARIUM_GATE_READS=mode)
            server = here.server(args.server, f"{mode}-{size}")
            checked(server)
            version = fill(here.database, 1, size)[0]
            if mode != "full":
                until(600, "the indexes", lambda: server.said("the indexes for append checks by key are ready"))
            before = {kind: gates(server, kind) for kind in ("whole", "keyed", "equal", "different")}
            answers[mode] = play(server, version, proposals(args.rounds))
            child = server.version(version)
            answers[mode] += play(server, child, proposals(args.rounds))
            moved = {kind: gates(server, kind) - count for kind, count in before.items()}
            if mode == "compare":
                compared = moved["equal"] > 0 and moved["whole"] == 0 and moved["different"] == 0
                report.check(f"{size} claims: compare has compared and found no difference", compared, moved)
            if mode == "keyed":
                report.check(f"{size} claims: keyed has read by key only", moved["keyed"] > 0 and moved["whole"] == 0, moved)
            single = [server.claim(version, f"time{n}", "x").seconds for n in range(50)]
            times[mode] = millis(single[10:])
            here.stop()
            here.database.drop()
        for mode in ("compare", "keyed"):
            wrong = [(a, b) for a, b in zip(answers["full"], answers[mode]) if a != b]
            report.check(f"{size} claims: {len(answers['full'])} answers of {mode} equal those of full", not wrong, json.dumps(wrong[:2]))
        report.measure(f"append_ms_{size}_claims", times)


def change(args, report, stack):
    """A rolling change of the setting loses no append and no finding."""
    need(args.servers >= 2, "this case needs --servers 2 or more")
    here = world(args, stack)
    data = here.database
    servers = [here.server(args.server, f"s{n}", MUNARIUM_GATE_READS="full") for n in range(args.servers)]
    checked(servers[0])
    until(120, "the division", lambda: (servers[0].metric(PARTS) or 0) > 1)
    versions = fill(data, 4, 2000, parts=True)
    serial = itertools.count()
    out = set()
    disputed = []
    conflicts = []

    def send(turn, version, key, value):
        """As behind a load balancer: each try goes to a Server that takes requests."""
        end = time.monotonic() + 60
        while True:
            ready = [s for s in servers if s not in out]
            server = ready[turn % len(ready)]
            answer = server.claim(version, key, value)
            if answer.slug != "head-conflict" or time.monotonic() > end:
                return answer
            conflicts.append(server.name)

    def append(number):
        n = next(serial)
        version = versions[n % 4]
        first = send(n, version, f"c{n}", "1")
        if first.status != 200:
            return repr(first)
        second = send(n + 1, version, f"c{n}", "2")
        if second.status != 200:
            return repr(second)
        disputed.append(second.body["claim"]["status"] == "disputed" and bool(second.body["findings"]))
        return None

    with Load(append, threads=8) as load:
        for mode in ("keyed", "full"):
            for server in servers:
                # As behind a load balancer: first no new requests, then the stop.
                out.add(server)
                time.sleep(1)
                server.env["MUNARIUM_GATE_READS"] = mode
                need(server.stop() == 0, "a Server did not stop in order")
                server.start()
                out.discard(server)
                time.sleep(1)
            if mode == "keyed":
                until(900, "the indexes", lambda: data.value(INDEXES) == "3", every=1)
                time.sleep(5)
                by_key = sum(gates(s, "keyed") for s in servers)
    report.measure("pairs_of_appends", load.figures())
    report.measure("head_conflicts_that_were_tried_again", len(conflicts))
    report.check("no append failed", not load.failures, load.failures[:3])
    report.check("appends were checked by key in between", by_key > 0, by_key)
    report.check("every contradiction has its finding", all(disputed) and len(disputed) > 0, disputed.count(False))


def indexes(args, report, stack):
    """The Server that builds the indexes is stopped. Another one goes on."""
    here = world(args, stack, MUNARIUM_GATE_READS="full")
    data = here.database
    a = here.server(args.server, "a")
    checked(a)
    until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
    versions = fill(data, 20, max(1, args.claims // 20), parts=True)
    a.stop()
    a.env["MUNARIUM_GATE_READS"] = "keyed"
    b = here.server(args.server, "b", MUNARIUM_GATE_READS="full")
    serial = itertools.count()

    def append(number):
        answer = b.claim(versions[number], f"n{next(serial)}", "x")
        return None if answer.status == 200 else repr(answer)

    building = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND state = 'active' AND query LIKE 'CREATE INDEX CONCURRENTLY%'"
    unfinished = "SELECT count(*) FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE NOT i.indisvalid AND c.relname LIKE '%newest_of%' AND c.relkind = 'i'"
    with Load(append, threads=8, pause=0.01) as load:
        a.start()
        until(300, "the build", lambda: data.value(building) != "0", every=0.05)
        a.kill()
        # The backend ends when it notices that its client has gone.
        data.sql("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND query LIKE 'CREATE INDEX CONCURRENTLY%'")
        time.sleep(1)
        left = data.value(unfinished)
        interrupted = data.value(INDEXES) != "3"
        c = here.server(args.server, "c", MUNARIUM_GATE_READS="keyed")
        before = gates(c, "whole")
        early = c.claim(versions[0], "early", "x")
        whole = gates(c, "whole") - before
        done = data.value(INDEXES) == "3"
        began = time.monotonic()
        until(4 * 3600, "the indexes", lambda: c.said("the indexes for append checks by key are ready"))
        report.measure("seconds_of_the_second_build", round(time.monotonic() - began, 1))
    report.check("the build was interrupted", interrupted, "the table is too small; use more --claims")
    report.measure("indexes_left_unfinished", int(left))
    if not done:
        report.check("until the end the checks read all claims", early.status == 200 and whole >= 1, (early, whole))
    report.check("no unfinished index is left", data.value(unfinished) == "0", data.value(unfinished))
    report.measure("appends_ms", load.figures())
    report.check("the appends went on", not load.failures, load.failures[:3])
    before = gates(c, "keyed")
    report.check("then they read by key", c.claim(versions[0], "late", "x").status == 200 and gates(c, "keyed") > before)


@by_name
def reads(args, report, stack):
    """Fact reads at the head and at a pin, for each size."""
    here = world(args, stack)
    data = here.database
    a = here.server(args.server, "a")
    checked(a)
    until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
    for size in args.sizes:
        version = fill(data, 1, size, name=f"size{size}", parts=True)[0]
        path = f"/v1/versions/{version}/facts"
        row = {}
        for what, query, times in (
            ("newest 50", "?limit=50", 60),
            ("newest 50 at a pin", f"?limit=50&as_of_seq={size // 2}", 60),
            ("newest 50 of a rare scope", "?limit=50&scope_prefix=rare", 12),
            ("newest 50 of an absent scope", "?limit=50&scope_prefix=absent", 12),
            ("all of one scope", "?scope_prefix=scope.3", 4),
        ):
            answers = [a.call("GET", path + query, timeout=900) for _ in range(times)]
            need(all(r.status == 200 for r in answers), f"{what} answered {answers[0]}")
            row[what] = millis([r.seconds for r in answers[times // 6 :]])
        report.measure(f"{size} claims", row)
        if args.goals:
            for what in ("newest 50", "newest 50 at a pin"):
                report.check(f"{size} claims: {what} under 20 ms", row[what]["median"] < 20, row[what])


@by_name
def rates(args, report, stack):
    """Committed appends a second of sixteen writers."""
    figures = {}
    for with_indexes, delay in ((False, 0), (False, 1), (True, 0), (True, 1)):
        here = world(args, stack, MUNARIUM_GATE_READS="keyed" if with_indexes else "full")
        data = here.database
        settings = {}
        if delay:
            lag = Lag(args.admin, delay)
            stack.callback(lag.close)
            # No MUNARIUM_DATABASE_DIRECT_URL: Server would take the proxy for a pooler.
            settings = {"MUNARIUM_DATABASE_URL": data.url(port=lag.port)}
        a = here.server(args.server, "a", **settings)
        checked(a)
        until(120, "the division", lambda: (a.metric(PARTS) or 0) > 1)
        small = fill(data, 16, 100, name="small", parts=True)
        large = fill(data, 1, args.sizes[-1], name="large", parts=True)
        if with_indexes:
            until(900, "the indexes", lambda: a.said("the indexes for append checks by key are ready"))
        for name, versions in (("one small lineage", small[:1]), ("sixteen lineages", small), (f"one lineage of {args.sizes[-1]}", large)):
            serial = itertools.count()
            seen, conflicts = [], []

            def append(number):
                n = next(serial)
                answer = a.claim_again(conflicts, versions[number % len(versions)], f"{name[:3]}{n}", "x")
                if answer.status != 200:
                    return repr(answer)
                seen.append((answer.body["claim"]["version_id"], answer.body["claim"]["seq"]))
                return None

            with Load(append, threads=16) as load:
                time.sleep(args.seconds)
            what = f"{name}, {delay} ms, {'keyed' if with_indexes else 'full'}"
            figures[what] = {**load.figures(), "head_conflicts_tried_again": len(conflicts)}
            report.measure(what, figures[what])
            report.check(f"{what}: none failed and no number was given twice", not load.failures and len(set(seen)) == len(seen), load.failures[:3])
            if args.goals and name == "one small lineage" and delay:
                report.check(f"{what}: at least 500 a second", figures[what]["per_second"] >= 500, figures[what])
        report.measure(
            f"bytes of claims and its indexes, {'keyed' if with_indexes else 'full'}, {delay} ms",
            [int(n) for n in data.rows("SELECT sum(pg_table_size(relid)), sum(pg_indexes_size(relid)) FROM pg_partition_tree('claims') WHERE isleaf")[0]],
        )
        here.stop()
        here.database.drop()


def options(parser):
    parser.add_argument("--sizes", type=sizes, default=[1_000, 100_000], help="claims of a lineage, comma separated (1000,100000)")
    parser.add_argument("--claims", type=int, default=1_000_000, help="stored claims in the case indexes (1000000)")
    parser.add_argument("--servers", type=int, default=2, help="in the case change (2)")
    parser.add_argument("--rounds", type=int, default=10, help="of proposals in the case keyed (10)")
    parser.add_argument("--seconds", type=int, default=30, help="of each rate (30)")
    parser.add_argument("--goals", action="store_true", help="check the assumed targets of reads and rates")


if __name__ == "__main__":
    main(__doc__, {f.__name__: f for f in (ledger, keyed, change, indexes, reads, rates)}, options)
