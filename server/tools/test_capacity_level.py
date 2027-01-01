# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the level cases of the capacity runner.

The short runs here go against a stand-in on the loopback interface that keeps
its own log of every request. They show that the runner counts right. They are
not measurements of a Server.
"""

import base64
import contextlib
import json
import tempfile
import threading
import time
import types
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import patch

import capacity as cap

PROBLEM = "https://munarium.ioka.io/problems/"


class StandIn(ThreadingHTTPServer):
    """Answers the routes of the mix and logs what it did with each request."""

    daemon_threads = True

    def __init__(
        self,
        *,
        refuse_search=0,
        fail_append=0,
        unrecorded_read=0,
        pending_read=0,
        foreign_fact=0,
        wrong_session=0,
        damaged_original=0,
        partial_original=0,
    ):
        super().__init__(("127.0.0.1", 0), Handler)
        self.faults = {
            "search": refuse_search,
            "append": fail_append,
            "read": unrecorded_read,
            "pending": pending_read,
            "fact": foreign_fact,
            "turn": wrong_session,
            "original": damaged_original,
            "partial": partial_original,
        }
        self.lock = threading.Lock()
        self.log = {}
        self.records = []
        self.seen = {"search": 0, "append": 0, "read": 0, "turn": 0, "original": 0}
        self.refused = 0
        self.documents = {}
        self.facts = {}
        self.public = {}
        self.runbooks = {}
        self.sessions = {}
        self.answer = "Cedar stand-in"

    def note(self, **entry):
        # Three records share each instant, as rows of one batch do.
        self.records.append(dict(entry, created_at=str(len(self.records) // 3)))

    def number(self, kind):
        with self.lock:
            self.seen[kind] += 1
            return self.seen[kind]


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(
        self, status, data, *, record=True, content="application/json", digest=None
    ):
        server = self.server
        raw = data if isinstance(data, bytes) else json.dumps(data).encode()
        self.send_response(status)
        self.send_header("Content-Type", content)
        self.send_header("Content-Length", str(len(raw)))
        if digest:
            self.send_header("x-content-sha256", digest)
        if record is not None and not self.path.startswith("/v1/reports/audit"):
            with server.lock:
                request = f"r{len(server.log)}"
                server.log[request] = (self.path, status)
                uid = self.headers["X-Munarium-Uid"]
                if len(server.log) % 7 == 0:
                    server.note(uid="system", status=200)
                if record == "pending":
                    server.note(request_id=request, uid=uid)
                elif record:
                    server.note(request_id=request, uid=uid, status=status)
            self.send_header("x-munarium-request-id", request)
        self.end_headers()
        self.wfile.write(raw)

    def problem(self, status, slug, *, record=True):
        body = {"type": PROBLEM + slug, "status": status}
        self.reply(status, body, record=record, content="application/problem+json")

    def passage(self, col):
        number, source, digest, text, _ = self.server.documents[col][0]
        hit = {
            "source_id": source,
            "source_path": f"{col}/{number}.txt",
            "source_content_hash": digest,
            "chunk_id": f"chunk-{source}",
            "text": text,
        }
        envelope = {
            "index_version": "one",
            "event_watermark": 0,
            "chunk_ids": [hit["chunk_id"]],
            "source_ids": [source],
            "source_paths": [hit["source_path"]],
            "source_content_hashes": [digest],
        }
        return hit, envelope

    def do_GET(self):
        server = self.server
        path, _, query = self.path.partition("?")
        if path == "/v1/reports/audit":
            fields = dict(pair.split("=") for pair in query.split("&"))
            size = int(fields["limit"])
            with server.lock:
                if "cursor" in fields:
                    end = int(fields["cursor"])
                elif "before" in fields:
                    # The older parameter is a time: it leaves out its whole instant.
                    end = 3 * int(fields["before"])
                else:
                    end = len(server.records)
                entries = server.records[max(0, end - size) : end][::-1]
            more = end > size
            page = {
                "entries": entries,
                "next_cursor": str(end - size) if more else None,
                "next_before": entries[-1]["created_at"] if more else None,
            }
            self.reply(200, page)
        elif path.startswith("/v1.2/collections/"):
            # An original is served only as cited: collection, source, digest
            # and the index version of the citation.
            _, _, _, col, _, source, digest = path.split("/")
            n = server.number("original")
            with server.lock:
                found = [r for r in server.documents.get(col, []) if r[1] == source]
            if not found or found[0][2] != digest or query != "index_version=one":
                return self.problem(404, "not-found")
            data = found[0][4]
            if n == server.faults["original"]:
                data = data[:-1] + b"!"
            status = 206 if n == server.faults["partial"] else 200
            self.reply(status, data, content="application/octet-stream", digest=digest)
        elif path.endswith("/facts"):
            n = server.number("read")
            facts = server.facts[path.split("/")[3]][-50:]
            if n == server.faults["fact"]:
                facts = [*facts[:-1], dict(facts[-1], key="other1")]
            record = n != server.faults["read"]
            if n == server.faults["pending"]:
                record = "pending"
            self.reply(200, {"facts": facts}, record=record)
        elif path == "/v1/limits":
            self.reply(200, {"limits": [{"name": "requests", "value": 1}]})
        elif path == "/v1/reports/scale":
            self.reply(200, {"db_pool": {"max_connections": 4}})
        elif path.split("/")[3:] and path.split("/")[3] in server.sessions:
            self.reply(200, server.sessions[path.split("/")[3]])
        else:
            self.problem(404, "not-found")

    def do_POST(self):
        server = self.server
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        path = self.path
        if path == "/v1/ingest":
            data = base64.b64decode(body["content_base64"])
            col, name = body["filename"].split("/")
            number = int(name.split(".")[0])
            source = f"source-{number}"
            text = data.split(b"\n\n")[0].decode()
            row = (number, source, body["sha256"], text, data)
            with server.lock:
                server.documents.setdefault(col, []).append(row)
            self.reply(
                200, {"bound_to": [col], "sha256": body["sha256"], "source_id": source}
            )
        elif path == cap.SEARCH:
            n = server.number("search")
            if server.faults["search"] and n % server.faults["search"] == 0:
                with server.lock:
                    server.refused += 1
                return self.problem(503, "overloaded", record=None)
            hit, envelope = self.passage(body["collection"])
            self.reply(200, {"hits": [hit], "envelope": envelope})
        elif path == "/v1/access-tokens":
            with server.lock:
                n = len(server.log)
            self.reply(200, {"token": f"token-{n}", "jti": f"jti-{n}"})
        elif path == "/v1/versions":
            with server.lock:
                version = f"v{len(server.facts)}"
                server.facts[version] = []
            self.reply(200, {"version_id": version})
        elif path.endswith("/claims"):
            if not body["key"].startswith("k"):
                n = server.number("append")
                if n == server.faults["append"]:
                    return self.problem(500, "storage")
            with server.lock:
                facts = server.facts[path.split("/")[3]]
                claim = dict(
                    body,
                    id=f"{path}/{len(facts)}",
                    version_id=path.split("/")[3],
                    seq=len(facts) + 1,
                    status="accepted",
                    provenance="witnessed",
                )
                facts.append(claim)
            self.reply(200, {"claim": claim})
        elif path.startswith("/v1/runbooks/"):
            name = path.split("/")[3]
            with server.lock:
                session = f"s{len(server.runbooks)}"
                server.runbooks[session] = name.removesuffix("@1")
                server.sessions[session] = {
                    "session_id": session,
                    "uid": self.headers["X-Munarium-Uid"],
                    "runbook_ref": name,
                    "access_level": 0,
                    "compartments": [],
                    "state": "open",
                    "created_at": "2027-01-01T00:00:00Z",
                    "turns": [],
                }
            made = {"session_id": session, "runbook_ref": name}
            self.reply(200, dict(made, permitted_collections=[]))
        elif path.endswith("/close"):
            with server.lock:
                row = server.sessions[path.split("/")[3]]
                row["state"] = "closed"
            self.reply(200, row)
        elif path.endswith("/turns"):
            session = path.split("/")[3]
            n = server.number("turn")
            with server.lock:
                row = server.sessions[session]
                row["turns"].append({"ordinal": len(row["turns"]) + 1})
                ordinal = len(row["turns"])
            if row["state"] != "open":
                return self.problem(409, "session-closed")
            cols = server.public[server.runbooks[session]]
            found = [(col, *self.passage(col)) for col in cols]
            result = {
                "session_id": "another" if n == server.faults["turn"] else session,
                "ordinal": ordinal,
                "collections_searched": cols,
                "skipped": [],
                "envelopes": [{"collection": c, "envelope": e} for c, _, e in found],
                "hits": [dict(h, collection=c) for c, h, _ in found],
            }
            if body["complete"]:
                result["completion"] = {"text": server.answer, "model": "orchard"}
            self.reply(200, result)
        else:
            self.problem(404, "not-found")


class Shelf:
    """Two lineages in memory, answered the way the fact routes answer."""

    rw = ("rw", "writer", 0)

    def __init__(self):
        self.rows = {"a": [], "b": []}
        self.answer = lambda lineage: self.rows[lineage][-50:]

    def write(self, lineage, key):
        rows = self.rows[lineage]
        claim = {
            "claim_type": "fact",
            "subject": "orchard",
            "key": key,
            "value": "cedar",
            "version_id": lineage,
            "seq": len(rows) + 1,
            "status": "accepted",
        }
        rows.append(claim)
        return claim

    def call(self, actor, path, body=None):
        lineage = path.split("/")[3]
        if body is None:
            return {"facts": self.answer(lineage)}
        return {"claim": self.write(lineage, body["key"])}


def small(seconds, peak_seconds, tenants=1, variant=None):
    """level-small with its rates kept and a fixture of a few rows."""
    doc = json.loads(cap.FILE.read_bytes())
    row = doc["levels"]["level-small"]
    row.update(
        tenants=tenants,
        users=4 * tenants,
        collections=3 * tenants,
        documents=3 * tenants,
        chunks=30 * tenants,
        lineages=2 * tenants,
        facts=16,
        largest_lineage=10,
        largest_collection=10,
        hot_tenant_percent=100 if tenants == 1 else 60,
    )
    return cap.load_level(
        "level-small",
        json.dumps(doc),
        seconds=seconds,
        peak_seconds=peak_seconds,
        variant=variant,
    )


class Run:
    """One short run of a level case against the stand-in, with its receipt."""

    def __init__(self, case, settings=None, **faults):
        self.levels = []
        self.settings = settings
        outer = self

        class Watched(cap.Level):
            patience = 0

            def __init__(self, *args):
                super().__init__(*args)
                outer.levels.append(self)

        with contextlib.ExitStack() as stack:
            self.server = server = stack.enter_context(StandIn(**faults))
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            stack.callback(thread.join)
            stack.callback(server.shutdown)
            stack.enter_context(patch.object(cap, "Level", Watched))
            path = Path(stack.enter_context(tempfile.TemporaryDirectory())) / "receipt"
            self.exit = cap.record(path, case, None, runner=self.drive)
            self.receipt = json.loads(path.read_bytes())

    def drive(self, case, args, data):
        origin = cap.target(f"http://127.0.0.1:{self.server.server_port}", None)
        pairs = [{"rw": f"rw{i}", "mgmt": f"mgmt{i}"} for i in range(case["tenants"])]
        client = cap.Client(origin, pairs)
        fixture = types.SimpleNamespace(answer=self.server.answer)
        with contextlib.closing(client):
            tenants = []
            for i in range(case["tenants"]):
                cols = [f"t{i}c{j}" for j in range(3)]
                tenant = cap.Tenant(
                    client.call,
                    (f"rw{i}", "writer", i),
                    (f"mgmt{i}", "manager", i),
                    cols,
                    [(f"token{i}{k}", f"user{i}{k}", i) for k in range(4)],
                    case["seed"],
                )
                for j, col in enumerate(cols):
                    tenant.ingest(col, 10 * i + j)
                self.server.public[cols[0]] = cols[:-1]
                tenants.append(tenant)
            data["fixture"] = {"largest_collection": 10}
            if self.settings is not None:
                data["settings"] = self.settings
            cap.level_scenarios(case, tenants, None, fixture, data, client)

    def rows(self, **where):
        return [
            r
            for r in self.receipt["raw"]
            if all(r.get(k) == v for k, v in where.items())
        ]

    def named(self, **where):
        return [
            e
            for e in self.receipt["level"]["not_reached"]
            if all(e.get(k) == v for k, v in where.items())
        ]


class Cases(unittest.TestCase):
    def test_each_level_holds_its_whole_mix(self):
        for name, rate in zip(cap.LEVELS, (20, 200, 1000, 3000)):
            case = cap.load_level(name)
            self.assertEqual(sum(case["mix"].values()), rate * 1000)
            self.assertEqual(case["chunks"], case["documents"] * 10)
            self.assertEqual(case["divided_by"], 1)
        case = cap.load_level("level-small")
        self.assertEqual(
            [case[k] for k in cap.LEVEL_SIZES],
            [1, 100, 10, 100000, 1000000, 100, 100000, 10000, 250000],
        )
        counts, seconds = cap.planned(case, "sustained")
        self.assertEqual(seconds, 3600)
        self.assertEqual(
            counts,
            dict(
                zip(
                    cap.KINDS,
                    (1440, 1080, 4680, 2520, 14400, 36000, 2520, 3600, 360, 5400),
                )
            ),
        )
        counts, seconds = cap.planned(case, "peak")
        self.assertEqual(
            (counts["search"], counts["document"], seconds), (4800, 120, 600)
        )

    def test_level_cases_are_closed_and_leave_the_old_cases_alone(self):
        for path, key, value in [
            (("levels",), "extra", 1),
            (("levels", "level-small"), "extra", 1),
            (("levels", "level-xl", "mix"), "extra", 1),
            (("levels", "level-medium", "mix"), "search", 40001),
            (("levels", "level-large"), "chunks", 1),
            (("levels", "level-medium"), "largest_collection", 2000005),
            (("levels", "level-medium"), "largest_collection", 10),
            (("levels", "level-small", "objectives"), "lost_audit", 1),
        ]:
            doc = json.loads(cap.FILE.read_bytes())
            row = doc
            for step in path:
                row = row[step]
            row[key] = value
            with self.subTest(path=path, key=key), self.assertRaises(ValueError):
                cap.load_level("level-small", json.dumps(doc))
            with self.subTest(path=path, old=True), self.assertRaises(ValueError):
                cap.load("smoke", json.dumps(doc))
        with self.assertRaises(ValueError):
            cap.load("level-small")
        with self.assertRaises(ValueError):
            cap.load_level("small")

    def test_a_file_without_level_cases_still_loads_its_old_cases(self):
        doc = json.loads(cap.FILE.read_bytes())
        del doc["levels"]
        self.assertEqual(cap.load("smoke", json.dumps(doc)), cap.load("smoke"))
        with self.assertRaises(ValueError):
            cap.load_level("level-small", json.dumps(doc))

    def test_a_divided_level_keeps_its_shape(self):
        case = cap.load_level("level-xl", divide=1000)
        t, u, c, d, h, n, f, big, wide = (case[k] for k in cap.LEVEL_SIZES)
        self.assertEqual((t, u, c, d, h), (20, 50, 40, 20000, 200000))
        self.assertEqual((n, f, big, wide), (100, 100000, 100, 20000))
        self.assertEqual(sum(case["mix"].values()), 3000)
        self.assertEqual(case["divided_by"], 1000)
        # One lineage holds every fact, and the largest collection is never
        # smaller than the mean: the case states what the fixture will hold.
        case = cap.load_level("level-small", divide=100)
        self.assertEqual(
            [case[k] for k in cap.LEVEL_SIZES[3:]], [1000, 10000, 1, 1000, 1000, 5000]
        )
        self.assertIn("1, 2, 4, 8 and 16 Servers", cap.variants("level-xl"))
        self.assertEqual(cap.variants("level-large"), cap.VARIANTS)
        for bad in (0, -1, 1.5):
            with self.assertRaises(ValueError):
                cap.load_level("level-xl", divide=bad)

    def test_a_variant_run_changes_one_thing_of_the_case(self):
        base = cap.load_level("level-medium")
        only = cap.load_level("level-medium", variant="only-search")
        self.assertEqual(only["mix"], dict.fromkeys(cap.KINDS, 0) | {"search": 40000})
        even = cap.load_level("level-medium", variant="even-tenants")
        alone = cap.load_level("level-medium", variant="one-tenant")
        self.assertEqual(
            (base["hot_tenant_percent"], even["hot_tenant_percent"]), (60, None)
        )
        self.assertEqual(alone["hot_tenant_percent"], 100)
        hot = cap.load_level("level-medium", variant="hot-lineage")
        wide = cap.load_level("level-medium", variant="16-lineages")
        self.assertEqual((hot["lineage_spread"], wide["lineage_spread"]), (1, 16))
        # Every run leaves the rest of the case as it is.
        for case, changed in (
            (only, "mix"),
            (even, "hot_tenant_percent"),
            (alone, "hot_tenant_percent"),
            (hot, "lineage_spread"),
            (cap.load_level("level-medium", variant="quota-off"), None),
            (cap.load_level("level-xl", variant="servers-16"), None),
        ):
            like = cap.load_level(case["name"])
            rest = {k: v for k, v in case.items() if k not in ("variant", changed)}
            self.assertEqual(rest, {k: v for k, v in like.items() if k != changed})
        for name, run, divide in (
            ("level-medium", "only-code_mode", 1),
            ("level-medium", "servers-16", 1),
            ("level-medium", "both", 1),
            ("level-small", "even-tenants", 1),
            ("level-small", "one-tenant", 1),
            ("level-medium", "16-lineages", 100),
            ("level-small", "only-document", 1000),
        ):
            with self.subTest(run=run, name=name), self.assertRaises(ValueError):
                cap.load_level(name, divide=divide, variant=run)

    def test_the_lineage_runs_send_to_the_first_or_to_the_first_sixteen(self):
        def spread(case):
            level = cap.Level(case, [None], None, None)
            level.lineages[0] = list(range(40))
            return {level.lineage(0, n) for n in range(200)}

        case = small(3, 1)
        self.assertEqual(spread(case), set(range(40)))
        self.assertEqual(spread(dict(case, lineage_spread=1)), {0})
        self.assertEqual(spread(dict(case, lineage_spread=16)), set(range(16)))

    def test_timetable_spaces_each_kind_at_its_own_rate(self):
        events = list(cap.timetable({"search": 4, "append": 1}, 2))
        self.assertEqual(
            [(due, kind, j) for due, _, kind, j in events],
            [
                (0.25, "search", 0),
                (0.75, "search", 1),
                (1.0, "append", 0),
                (1.25, "search", 2),
                (1.75, "search", 3),
            ],
        )

    def test_hot_tenant_gets_its_share_evenly(self):
        case = small(1, 1, tenants=3)
        level = cap.Level(case, [None] * 3, None, None)
        placed = [level.place(j) for j in range(100)]
        self.assertEqual([placed.count(i) for i in range(3)], [60, 20, 20])
        self.assertLess(max(placed[j : j + 10].count(0) for j in range(90)), 8)

    def test_an_even_run_gives_every_tenant_the_same_number(self):
        case = small(1, 1, tenants=3, variant="even-tenants")
        level = cap.Level(case, [None] * 3, None, None)
        placed = [level.place(j) for j in range(100)]
        self.assertEqual(placed[:4], [0, 1, 2, 0])
        self.assertEqual([placed.count(i) for i in range(3)], [34, 33, 33])

    def test_a_servers_run_needs_that_many_configured_servers(self):
        class Reached(Exception):
            pass

        def client(count):
            def call(actor, path, *args, **more):
                if path == "/v1/limits":
                    return {"limits": [{"name": "requests", "value": 1}]}
                if path == "/v1/reports/scale":
                    pool = {"max_connections": 4}
                    return {"db_pool": pool, "replica_count": count, "admission": []}
                raise Reached

            return types.SimpleNamespace(call=call)

        pairs = [{"rw": "a", "mgmt": "b"}, {"rw": "c", "mgmt": "d"}]
        fixture = types.SimpleNamespace(server_port=1)
        for run, count, passes in (
            (None, 1, True),
            (None, 2, False),
            ("servers-1", 1, True),
            ("servers-2", 2, True),
            ("servers-2", 1, False),
            ("servers-2", 4, False),
        ):
            case = small(1, 1, variant=run)
            self.assertEqual(cap.servers(case), 2 if run == "servers-2" else 1)
            # Past the check of the settings the setup goes on to its next call.
            error = Reached if passes else cap.Broken
            with self.subTest(run=run, count=count), self.assertRaises(error):
                cap.setup(case, pairs, client(count), fixture, {})

    def test_a_variant_run_that_would_send_nothing_is_refused(self):
        def load(run, **shape):
            return cap.load_level("level-small", variant=run, **shape)

        # A rate above zero that gives no whole request in either window.
        with self.assertRaises(ValueError):
            load("only-document", seconds=1, peak_seconds=1)
        with self.assertRaises(ValueError):
            load("quota-off", divide=10001)
        # Requests in one window are enough.
        case = load("only-document", seconds=10, peak_seconds=1)
        counts = [cap.planned(case, p)[0]["document"] for p in ("sustained", "peak")]
        self.assertEqual(counts, [1, 0])

    def test_late_requests_are_not_sent_and_are_counted(self):
        rows = []
        with patch.object(cap, "clock", side_effect=[0, 9, 9, 9, 9, 9, 9, 9]):
            cap.offer_mix(
                rows,
                "peak",
                {"search": 2, "append": 1},
                3,
                2,
                lambda j: 0,
                lambda row, latest: self.fail("late start"),
            )
        self.assertEqual([r["outcome"] for r in rows], ["not_started"] * 3)
        self.assertEqual([r["kind"] for r in rows], ["search", "append", "search"])

    def test_the_window_is_waited_out_and_an_unavailable_request_is_not_sent(self):
        @contextlib.contextmanager
        def request(row, latest):
            if row["kind"] == "append":
                raise cap.Unstarted("no session is open")
            yield lambda: time.sleep(0.2)

        rows = []
        began = cap.clock()
        window, drain = cap.offer_mix(
            rows, "peak", {"search": 2, "append": 1}, 0.4, 4, lambda j: 0, request
        )
        self.assertGreaterEqual(cap.clock() - began, 0.4)
        self.assertGreaterEqual(window, 0.4)
        self.assertGreater(drain, 0.05)
        self.assertEqual(
            [(r["kind"], r["outcome"]) for r in rows],
            [
                ("search", "completed"),
                ("append", "not_started"),
                ("search", "completed"),
            ],
        )
        self.assertEqual(
            [r.get("unavailable") for r in rows], [None, "no session is open", None]
        )

    def test_audit_follows_the_cursor_and_awaits_a_result(self):
        pages = {
            "": {
                "entries": [
                    {"uid": "system", "status": 200},
                    {"request_id": "a", "uid": "u", "status": 200},
                ],
                "next_cursor": "c1",
                "next_before": "7",
            },
            "cursor=c1": {"entries": [{"request_id": "b", "uid": "u"}]},
        }
        asked = []

        def call(manager, path):
            asked.append(path.partition("limit=200")[2].lstrip("&"))
            return pages[asked[-1]]

        expected = {"a": ("u", 200), "b": ("u", 200)}
        lost = {}
        # An admission without a result is neither a record nor an error.
        self.assertEqual(cap.audit(call, None, expected, 0, lost=lost), 2)
        self.assertEqual(lost, {"b": ("u", 200)})
        self.assertEqual(asked, ["", "cursor=c1"])
        pages["cursor=c1"]["entries"][0]["status"] = 200
        lost = {}
        cap.audit(call, None, expected, 0, lost=lost)
        self.assertEqual(lost, {})
        pages["cursor=c1"]["entries"][0]["status"] = 500
        with self.assertRaises(cap.Broken):
            cap.audit(call, None, expected, 0, lost={})
        # A Server that offers no cursor is still read by time.
        del asked[:]
        pages[""].pop("next_cursor")
        pages["before=7"] = {
            "entries": [{"request_id": "b", "uid": "u", "status": 200}]
        }
        cap.audit(call, None, expected, 0)
        self.assertEqual(asked, ["", "before=7"])

    def test_a_session_in_use_is_not_closed_and_a_closing_one_gets_no_turn(self):
        level = cap.Level(small(1, 1), [None], None, None)
        soon = lambda: cap.clock() + 0.05
        with self.assertRaises(cap.Unstarted):
            level.take("turn_answer", 0, 0, soon())
        slot = level.slot(0, 0)
        slot.update(id="a", actor=("token", "user", 0))
        slot["ready"].set()
        level.recent[0].append(slot)
        held = level.take("turn_answer", 0, 0, soon())
        self.assertEqual((held, slot["users"]), ((slot, True), 1))
        close = 3 * level.lag + 2
        with self.assertRaisesRegex(cap.Unstarted, "in use"):
            level.take("session", 0, close, soon())
        # The close did not start, and the session is already out of the choice.
        with self.assertRaisesRegex(cap.Unstarted, "no session"):
            level.take("turn_retrieval", 0, 1, soon())
        with self.assertRaisesRegex(cap.Unstarted, "not open"):
            level.take("session", 0, 3 * level.behind + 1, soon())
        level.release(held)
        self.assertEqual(level.take("session", 0, close, soon()), (slot, False))
        # A session that never opened gives its read up at the latest start.
        began = cap.clock()
        with self.assertRaisesRegex(cap.Unstarted, "not open"):
            level.take("session", 0, 3 * (level.behind + 9) + 1, soon())
        self.assertLess(cap.clock() - began, 1)


class FactReads(unittest.TestCase):
    """A fact read is compared with what this run wrote to its lineage."""

    def setUp(self):
        self.shelf = shelf = Shelf()
        self.level = level = cap.Level(small(3, 1), [shelf], None, None)
        level.tail = 60
        level.lineages[0] = ["a", "b"]
        level.books[0] = [level.book(), level.book()]
        # The same keys in both lineages, as every lineage of a fixture has them.
        for at, (lineage, size) in enumerate((("a", 130), ("b", 70))):
            for key in range(size):
                level.fact(shelf, lineage, f"k{key}", level.books[0][at])
        level.phase = "sustained"

    def read(self, n=0):
        return self.level.fact_read(self.shelf, 0, n, None)

    def refused(self, n=0):
        with self.assertRaises(cap.Broken) as caught:
            self.read(n)
        self.assertEqual(str(caught.exception), "facts")

    def test_the_newest_facts_of_each_lineage_pass_before_and_after_appends(self):
        level, shelf = self.level, self.shelf
        # Of 130 facts written 69 are remembered, and they still cover a read.
        self.assertEqual(len(level.books[0][0]["order"]), 69)
        self.read(0)
        self.read(1)
        level.append(shelf, 0, 2, None)
        level.append(shelf, 0, 3, None)
        self.assertEqual(shelf.rows["a"][-1]["key"], "sustained2")
        self.assertEqual(shelf.rows["b"][-1]["key"], "sustained3")
        self.read(0)
        self.read(1)

    def test_an_append_under_way_may_be_in_the_answer_or_not(self):
        level, shelf = self.level, self.shelf
        level.books[0][0]["begun"].add("sustained8")
        self.read(0)
        shelf.write("a", "sustained8")
        self.read(0)
        # One write under way is one fact: it cannot fill two places.
        rows = shelf.rows["a"]
        twice = [*rows[-49:], dict(rows[-1], seq=rows[-1]["seq"] + 1)]
        shelf.answer = lambda lineage: twice
        self.refused(0)

    def test_appends_acknowledged_during_a_read_leave_no_gap_in_it(self):
        level, shelf = self.level, self.shelf
        rows = shelf.rows["a"]

        def during(cut):
            """Two appends are acknowledged while the read is under way."""

            def answer(lineage):
                shelf.answer = lambda lineage: rows[-50:]
                old = len(rows)
                level.append(shelf, 0, 2 * old, None)
                level.append(shelf, 0, 2 * old + 2, None)
                return cut(rows, old)

            return answer

        # The read ended before both, after the first, or after both.
        for cut in (
            lambda rows, old: rows[old - 50 : old],
            lambda rows, old: rows[old - 49 : old + 1],
            lambda rows, old: rows[old - 48 : old + 2],
        ):
            shelf.answer = during(cut)
            self.read(0)
        # It shows the second and leaves out the first.
        shelf.answer = during(lambda rows, old: [*rows[old - 49 : old], rows[old + 1]])
        self.refused(0)

    def test_the_facts_of_another_lineage_fail(self):
        shelf = self.shelf
        shelf.answer = lambda lineage: shelf.rows["b"][-50:]
        self.refused(0)
        # The same rows under the name of the lineage asked for: sequence
        # numbers 21 to 70 of the other lineage are not its newest facts.
        shelf.answer = lambda lineage: [
            dict(row, version_id="a") for row in shelf.rows["b"][-50:]
        ]
        self.refused(0)

    def test_an_answer_older_than_an_acknowledged_append_fails(self):
        level, shelf = self.level, self.shelf
        level.append(shelf, 0, 2, None)
        shelf.answer = lambda lineage: shelf.rows[lineage][:-1][-50:]
        self.refused(0)
        # The other lineage got no append: its newest facts are still right.
        shelf.answer = lambda lineage: shelf.rows[lineage][-50:]
        self.read(1)

    def test_a_key_this_run_did_not_write_fails(self):
        shelf = self.shelf
        shelf.write("a", "peak10")
        self.refused(0)

    def test_a_gap_a_wrong_order_or_a_fact_not_accepted_fails(self):
        shelf = self.shelf
        rows = shelf.rows["a"]
        for answer in (
            [*rows[-51:-30], *rows[-29:]],
            [*rows[-49:], rows[-50]],
            [*rows[-50:-1], dict(rows[-1], status="disputed")],
            rows[-49:],
        ):
            shelf.answer = lambda lineage, answer=answer: answer
            self.refused(0)


class Citations(unittest.TestCase):
    """A citation is kept for the originals only when its whole answer passed."""

    def setUp(self):
        self.replies = []
        cols = ["c0", "c1", "c2"]
        reader = ("token", "user", 0)
        self.tenant = tenant = cap.Tenant(
            lambda *args, **more: self.replies.pop(0),
            ("rw", "writer", 0),
            ("mgmt", "manager", 0),
            cols,
            [reader],
            5,
        )
        self.hits = []
        for n, col in enumerate(cols[:2]):
            path = f"{col}/{n}.txt"
            digest = cap.sha(cap.document(5, n))
            tenant.sources[path] = (f"source-{n}", digest)
            self.hits.append(
                {
                    "collection": col,
                    "source_id": f"source-{n}",
                    "source_path": path,
                    "source_content_hash": digest,
                    "chunk_id": f"chunk-{n}",
                    "text": cap.document(5, n).split(b"\n\n")[0].decode(),
                }
            )

    def envelope(self, *hits):
        return {
            "index_version": "one",
            "event_watermark": 0,
            "chunk_ids": [h["chunk_id"] for h in hits],
            "source_ids": [h["source_id"] for h in hits],
            "source_paths": [h["source_path"] for h in hits],
            "source_content_hashes": [h["source_content_hash"] for h in hits],
        }

    def test_a_search_with_a_bad_last_hit_leaves_no_citation(self):
        tenant, (first, _) = self.tenant, self.hits
        second = dict(first, chunk_id="chunk-9")
        bad = dict(second, text="another text")
        for last, kept in ((bad, 0), (second, 2)):
            self.replies = [
                {"hits": [first, last], "envelope": self.envelope(first, last)}
            ]
            try:
                tenant.search(tenant.readers[0], "c0")
            except cap.Broken as e:
                self.assertEqual((str(e), kept), ("provenance", 0))
            self.assertEqual(len(tenant.cites), kept)

    def test_a_turn_with_a_wrong_completion_leaves_no_citation(self):
        tenant, hits = self.tenant, self.hits
        level = types.SimpleNamespace(fixture=types.SimpleNamespace(answer="Cedar"))
        slot = {"id": "s1", "actor": tenant.readers[0]}
        for text, kept in (("Birch", 0), ("Cedar", 2)):
            self.replies = [
                {
                    "session_id": "s1",
                    "ordinal": 1,
                    "collections_searched": ["c0", "c1"],
                    "skipped": [],
                    "envelopes": [
                        {"collection": h["collection"], "envelope": self.envelope(h)}
                        for h in hits
                    ],
                    "hits": hits,
                    "completion": {"text": text, "model": "orchard"},
                }
            ]
            try:
                cap.Level.turn(level, tenant, slot, True)
            except cap.Broken as e:
                self.assertEqual((str(e), kept), ("answer", 0))
            self.assertEqual(len(tenant.cites), kept)


class ShortRuns(unittest.TestCase):
    def test_counts_equal_what_the_stand_in_answered(self):
        case = small(10, 3)
        run = Run(case)
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        self.assertEqual(receipt["capacity_statement"], cap.STATEMENT)
        self.assertIsNone(receipt["capacity_number"])
        level = receipt["level"]
        self.assertFalse(level["shown"])
        expected = {
            "sustained": dict(
                zip(cap.KINDS, (4, 3, 13, 7, 40, 100, 7, 10, 1, 15)),
            ),
            "peak": dict(zip(cap.KINDS, (2, 1, 7, 4, 24, 60, 4, 6, 0, 9))),
        }
        for phase, counts in expected.items():
            for kind, planned in counts.items():
                stats = level["windows"][phase][kind]
                sent = 0 if kind in cap.UNSENT else planned
                with self.subTest(phase=phase, kind=kind):
                    self.assertEqual(stats["planned"], planned)
                    self.assertEqual(stats["offered"], sent)
                    self.assertEqual(stats["succeeded"], sent)
                    self.assertEqual(stats["completed"], sent)
        # Each row made exactly the requests the stand-in logged as answered.
        proof = run.levels[0].proof
        made = [request for row in receipt["raw"] for _, request in proof[row["id"]]]
        self.assertEqual(len(made), len(set(made)))
        self.assertTrue(all(server.log[request][1] == 200 for request in made))
        self.assertEqual(
            server.seen,
            # One search more than the windows hold: it gives the first citation.
            {"search": 65, "append": 11, "read": 160, "turn": 10, "original": 11},
        )
        # Records of one instant fall on two pages, and some are not ours.
        self.assertGreater(len(server.records), 400)
        self.assertTrue(any("request_id" not in r for r in server.records))
        for phase, seconds in (("sustained", 10), ("peak", 3)):
            self.assertGreaterEqual(receipt["phases"][phase]["seconds"], seconds)
            self.assertGreaterEqual(receipt["phases"][phase]["drain_seconds"], 0)
        self.assertEqual(
            receipt["fixture"], {"largest_collection": 10, "largest_lineage": 10}
        )
        self.assertEqual(
            receipt["objectives"],
            {
                "success_per_mille": "met",
                "light_p95_ms": "not measured",
                "search_p95_ms": "not measured",
                "write_p95_ms": "not measured",
                "lost_audit": "met",
                "failed_assertions": "met",
            },
        )
        self.assertEqual(receipt["answered_without_audit"], 0)
        # What was not reached is named, item by item.
        for kind in cap.UNSENT:
            self.assertEqual(len(run.named(what="kind", kind=kind)), 2)
        # In the mix a kind is left out for its own reason: no request for
        # it yet, or a rate that gives no whole request in the window.
        self.assertEqual(
            [
                (e["phase"], e["reason"])
                for e in run.named(what="kind", kind="document")
            ],
            [("peak", "the rate gives less than one request in the window")],
        )
        self.assertEqual(
            {e["reason"] for e in run.named(what="kind", kind="code_mode")},
            set(cap.UNSENT.values()),
        )
        self.assertEqual(
            [e["variant"] for e in run.named(what="variant")], list(cap.VARIANTS)
        )
        self.assertEqual(len(run.named(what="fixture")), len(cap.FIXTURE_LIMITS))
        self.assertTrue(run.named(what="duration"))
        for what in ("rate", "not started", "unavailable", "size"):
            self.assertFalse(run.named(what=what), what)
        self.assertEqual(receipt["unoffered"], 10 + 6)

    def test_a_variant_run_is_named_and_is_not_the_level(self):
        run = Run(small(3, 1, variant="only-search"))
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["state"]), (0, "complete"))
        self.assertEqual(receipt["level"]["variant"], "only-search")
        self.assertFalse(receipt["level"]["shown"])
        # Only searches were sent, at the rate of the level.
        self.assertEqual({r["kind"] for r in receipt["raw"]}, {"search"})
        self.assertEqual(len(receipt["raw"]), 12 + 8)
        self.assertEqual(
            server.seen,
            {"search": 21, "append": 0, "read": 0, "turn": 0, "original": 0},
        )
        named = {e["variant"]: e for e in run.named(what="variant")}
        self.assertEqual(list(named), list(cap.VARIANTS))
        mine = named.pop("each kind alone")
        self.assertEqual(
            (mine["reason"], mine["run"]), ("one run of it", "only-search")
        )
        self.assertNotIn("setting", mine)
        self.assertEqual({e["reason"] for e in named.values()}, {"not run"})
        # In each window every other kind is outside the run, Code Mode too.
        others = run.named(what="kind", reason="not part of this run")
        self.assertEqual(len(run.named(what="kind")), len(others))
        for phase in ("sustained", "peak"):
            self.assertEqual(
                {e["kind"] for e in others if e["phase"] == phase},
                set(cap.KINDS) - {"search"},
            )
        self.assertTrue(run.named(what="run", reason="a variant run is not the level"))

    def test_a_declared_run_says_that_the_runner_did_not_check_it(self):
        run = Run(small(3, 1, variant="quota-off"))
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["level"]["variant"]), (0, "quota-off"))
        named = {e["variant"]: e for e in run.named(what="variant")}
        mine = named["request quota on and off"]
        self.assertEqual(
            (mine["reason"], mine["run"], mine["setting"]),
            ("one run of it", "quota-off", cap.DECLARED),
        )
        self.assertFalse(receipt["level"]["shown"])
        # The mix is the level's own.
        self.assertGreater(len({r["kind"] for r in receipt["raw"]}), 5)

    def test_a_servers_run_claims_the_check_of_the_number_only_when_it_ran(self):
        # This harness does not go through the setup, as a run that ended
        # before it: the receipt must not say that the number was checked.
        # Nor may it for a setup that found another number.
        for settings, text in (
            (None, cap.UNCHECKED),
            ([{"replicas": 1}], cap.UNCHECKED),
            ([{"replicas": 2}], cap.CONFIGURED),
        ):
            with self.subTest(settings=settings):
                run = Run(small(2, 1, variant="servers-2"), settings=settings)
                named = {e["variant"]: e for e in run.named(what="variant")}
                mine = named["1, 2, 4 and 8 Servers"]
                self.assertEqual((mine["run"], mine["setting"]), ("servers-2", text))

    def test_refusals_errors_and_a_missing_record_are_not_successes(self):
        case = small(4, 2, tenants=2)
        run = Run(
            case, refuse_search=5, fail_append=2, unrecorded_read=30, pending_read=31
        )
        receipt, server = run.receipt, run.server
        self.assertEqual((run.exit, receipt["failure"]), (1, "audit"))
        self.assertEqual(receipt["objectives"]["lost_audit"], "missed")
        # One answer has no record, and one has only an admission without a result.
        self.assertEqual(receipt["answered_without_audit"], 2)
        self.assertFalse(receipt["level"]["shown"])
        searches = run.rows(kind="search")
        refused = [r for r in searches if r["outcome"] == "refused"]
        self.assertEqual(len(searches), 16 + 16)
        self.assertEqual(len(refused), server.refused)
        self.assertEqual(server.refused, 32 // 5)
        failed = [r for r in run.rows(kind="append") if r["outcome"] == "failed"]
        self.assertEqual([r["status"] for r in failed], [500])
        self.assertTrue(failed[0]["audited"])
        reads = run.rows(kind="fact_read")
        self.assertEqual([r["outcome"] for r in reads], ["completed"] * len(reads))
        self.assertEqual(sum(not r["audited"] for r in reads), 2)
        windows = receipt["level"]["windows"]
        total = {
            kind: sum(windows[p][kind]["succeeded"] for p in windows)
            for kind in ("search", "append", "fact_read")
        }
        self.assertEqual(
            total,
            {
                "search": len(searches) - 6,
                "append": len(run.rows(kind="append")) - 1,
                "fact_read": len(reads) - 2,
            },
        )
        self.assertEqual(
            {e["kind"] for e in run.named(what="rate")},
            {"search", "append", "fact_read"},
        )
        # Both tenants were served, the hot one more.
        self.assertGreater(len(run.rows(tenant=0)), len(run.rows(tenant=1)))
        self.assertTrue(run.rows(tenant=1))
        self.assertTrue(run.named(what="run"))

    def test_a_reply_for_another_session_or_with_a_foreign_fact_fails(self):
        run = Run(small(3, 1), wrong_session=1, foreign_fact=3)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["state"]), (1, "failed"))
        self.assertEqual(receipt["objectives"]["failed_assertions"], "missed")
        wrong = {r["kind"]: r for r in receipt["raw"] if "rule" in r}
        self.assertEqual(
            {kind: r["rule"] for kind, r in wrong.items()},
            {"turn_answer": "session", "fact_read": "facts"},
        )
        self.assertIn(receipt["failure"], ("session", "facts"))
        self.assertEqual({r["outcome"] for r in wrong.values()}, {"failed"})
        windows = receipt["level"]["windows"]["sustained"]
        self.assertEqual(windows["turn_answer"]["succeeded"], 0)
        self.assertEqual(
            windows["fact_read"]["succeeded"], windows["fact_read"]["planned"] - 1
        )

    def test_an_original_with_other_bytes_than_the_cited_document_fails(self):
        # The second has one other byte. The third has the right bytes and the
        # right digest, its record is found, and its status is 206 for a whole
        # original.
        run = Run(small(3, 1), damaged_original=2, partial_original=3)
        receipt = run.receipt
        self.assertEqual((run.exit, receipt["failure"]), (1, "original"))
        wrong = [r for r in run.rows(kind="original") if "rule" in r]
        self.assertEqual(
            [(r["rule"], r["outcome"], r["audited"]) for r in wrong],
            [("original", "failed", True)] * 2,
        )
        self.assertIn(206, [status for _, status in run.server.log.values()])
        windows = receipt["level"]["windows"]
        self.assertEqual(
            sum(windows[p]["original"]["succeeded"] for p in windows),
            len(run.rows(kind="original")) - 2,
        )
        self.assertTrue(run.named(what="rate", kind="original"))

    def test_an_original_without_a_citation_is_not_started(self):
        level = cap.Level.__new__(cap.Level)
        level.tenants = [type("T", (), {"cites": []})()]
        with self.assertRaises(cap.Unstarted):
            level.take("original", 0, 0, 0)


if __name__ == "__main__":
    unittest.main()
