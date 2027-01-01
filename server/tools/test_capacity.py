# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the public capacity runner."""

import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import capacity as cap


class Signals(unittest.TestCase):
    def test_only_observed_signals_leave_the_list(self):
        def report(data):
            return {row["signal"] for row in cap.gaps(data)}

        missing = report({})
        self.assertEqual(missing, report({"matrix": "not measured"}))
        measured = {
            "counters_after": {
                "signals": {
                    "munarium_db_pool_wait_seconds_total": 0,
                    'munarium_cache_entries{cache="embedding"}': 3,
                }
            },
            "lens": {
                "signals": {
                    'munarium_lens_admission_expired_total{stage="reranking"}': 0,
                    'munarium_lens_execution_items_total{stage="reranking"}': 2,
                }
            },
            "matrix": {"signals": {"munarium_matrix_source_throttles_total": 4}},
        }
        self.assertEqual(
            missing - report(measured),
            {
                "explicit pool checkout wait",
                "embedding cache entry count",
                "expiry",
                "batch items",
                "connector throttle count",
            },
        )
        self.assertTrue(
            {
                "batch tokens",
                "source lag",
                "dynamodb pass bytes",
                "cosmos pass bytes",
                "document pass bytes",
                "evidence cache payload bytes",
                "database I/O and lock wait",
            }
            <= report(measured)
        )

    def test_receipt_uses_observations_from_each_process_without_summing(self):
        def run(case, args, data):
            key = "munarium_db_pool_wait_seconds_total"
            data["counters_before"] = {"signals": {key: 12}}
            data["restart"] = {
                "after_start": {
                    "signals": {
                        key: 0,
                        'munarium_cache_entries{cache="embedding"}': 1,
                    }
                }
            }
            data["matrix"] = {
                "signals": {'munarium_matrix_source_lag_seconds{kind="document"}': 0}
            }

        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "result.json"
            self.assertEqual(cap.record(path, cap.load("smoke"), None, runner=run), 0)
            report = json.loads(path.read_bytes())
            missing = {row["signal"] for row in report["unmeasured"]}
            self.assertNotIn("embedding cache entry count", missing)
            self.assertNotIn("explicit pool checkout wait", missing)
            self.assertNotIn("document modification age", missing)
            self.assertIn("source lag", missing)
            self.assertIn("evidence cache payload bytes", missing)
            self.assertEqual(
                report["restart"]["after_start"]["signals"][
                    "munarium_db_pool_wait_seconds_total"
                ],
                0,
            )

    def test_one_label_cannot_supply_a_missing_sibling(self):
        for kind in ("dynamodb", "document", "cosmos"):
            data = {
                "matrix": {
                    "signals": {
                        f'munarium_matrix_source_pass_bytes{{kind="{kind}"}}': 0
                    }
                },
                "counters_after": {
                    "signals": {
                        'munarium_cache_bytes{cache="evidence"}': 0,
                        'munarium_admission_wait_seconds_total{queue="inference"}': 0,
                    }
                },
            }
            missing = {row["signal"] for row in cap.gaps(data)}
            self.assertNotIn("evidence cache payload bytes", missing)
            self.assertIn("l1 cache payload bytes", missing)
            self.assertNotIn("inference admission wait", missing)
            self.assertIn("evidence admission wait", missing)
            self.assertIn("document modification age", missing)
            for sibling in ("dynamodb", "document", "cosmos"):
                self.assertEqual(f"{sibling} pass bytes" in missing, sibling != kind)

    def test_null_is_not_a_measurement(self):
        data = {"matrix": {"signals": {"munarium_matrix_source_throttles_total": None}}}
        self.assertEqual(cap.gaps(data), cap.gaps())

    def test_only_404_means_the_metrics_route_is_missing(self):
        with patch.object(cap, "connect") as connect:
            response = connect.return_value.getresponse.return_value
            response.status = 404
            self.assertEqual(cap.component_signals(None, "lens"), {})
            for status in (401, 503):
                response.status = status
                with self.assertRaisesRegex(cap.Broken, "metrics"):
                    cap.component_signals(None, "lens")
            response.status = 200
            response.read.return_value = b"unrelated_metric 1\n"
            self.assertEqual(cap.component_signals(None, "matrix"), {})

    def test_only_fixed_series_and_valid_samples_enter_the_receipt(self):
        series = 'munarium_matrix_source_pass_bytes{kind="dynamodb"}'
        lines = [
            f"{series} 0",
            'munarium_matrix_source_pass_bytes{kind="private"} 12',
            'munarium_matrix_source_pass_bytes{kind="dynamodb",tenant="private"} 5',
            "munarium_matrix_source_throttles_total_extra 50",
            "munarium_db_pool_wait_seconds_total 1",
        ]
        self.assertEqual(cap.signals("matrix", lines), {series: 0})
        for sample in ("-1", "nan", "inf", "bad", "1.5"):
            with self.subTest(sample), self.assertRaisesRegex(cap.Broken, "metrics"):
                cap.signals("matrix", [f"{series} {sample}"])
        with self.assertRaisesRegex(cap.Broken, "metrics"):
            cap.signals("matrix", [f"{series} 0", f"{series} 12"])

    def test_server_snapshots_include_zeroes_but_older_servers_do_not(self):
        with patch.object(cap, "connect") as connect:
            response = connect.return_value.getresponse.return_value
            response.status = 200
            base = b'munarium_build_info{version="test"} 1\nmunarium_interactions_queue_depth 0\n'
            response.read.return_value = base
            self.assertEqual(cap.counters(None)["signals"], {})
            response.read.return_value += b"munarium_db_pool_wait_seconds_total 0\n"
            self.assertEqual(
                cap.counters(None)["signals"],
                {"munarium_db_pool_wait_seconds_total": 0},
            )


class Workloads(unittest.TestCase):
    def test_reference_sizes(self):
        for name, sizes in {
            "small": (1, 10, 5, 2000, 20000, 1, 2),
            "medium": (3, 100, 25, 50000, 500000, 10, 10),
            "large": (10, 1000, 100, 500000, 5000000, 50, 50),
        }.items():
            case = cap.load(name)
            self.assertEqual(tuple(case[k] for k in cap.SIZES), sizes)
            self.assertEqual(
                case["objectives"]["p95_ms"], 1000 if name == "large" else 500
            )
            self.assertEqual(case["objectives"]["p99_ms"], 2000)
        self.assertEqual(cap.load("smoke")["objectives"], {})

    def test_closed_schema(self):
        for path in [
            (),
            ("cases",),
            ("cases", "small"),
            ("cases", "large", "objectives"),
        ]:
            doc = json.loads(cap.FILE.read_bytes())
            row = doc
            for key in path:
                row = row[key]
            row["extra"] = 1
            with self.assertRaises(ValueError):
                cap.load("smoke", json.dumps(doc))

    def test_bytes(self):
        data = cap.document(1, 0)
        self.assertNotIn(b"\r", data)
        self.assertEqual(len(data.split(b"\n\n")), 10)
        self.assertTrue(all(128 < len(p) <= 256 for p in data.split(b"\n\n")))
        self.assertNotEqual(data, cap.document(2, 0))
        self.assertEqual(
            cap.sha(data),
            "7449dbe70a2ee3024448bc60826b7a31a81decfac6c1bd845d8c1f19f954652d",
        )


class Timing(unittest.TestCase):
    def test_concurrent_load_outcomes(self):
        rows = []
        errors = [
            cap.Problem(503, "overloaded"),
            cap.Problem(429, "quota-exceeded"),
            cap.Problem(429, "rate-limited"),
            ConnectionRefusedError(),
            TimeoutError(),
            ValueError(),
        ]

        def send(_, i):
            raise errors[i]

        cap.offer(rows, "restart", [0], len(errors), 1, send)
        self.assertEqual(
            [r["outcome"] for r in rows],
            [
                "refused",
                "quota_refused",
                "failed",
                "connection_error",
                "timed_out",
                "failed",
            ],
        )
        stats = cap.summary(rows)
        for key in ("connection_error", "refused", "quota_refused", "timed_out"):
            self.assertEqual(stats[key], 1)
        self.assertEqual(stats["failed"], 2)

    def test_unplanned_quota_and_connection_errors_still_fail(self):
        for kind in ("quota_refused", "connection_error"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:

                def broken(case, args, data, kind=kind):
                    data["raw"].append({"outcome": kind, "phase": "mixed"})

                path = Path(tmp) / "receipt"
                self.assertEqual(
                    cap.record(path, cap.load("smoke"), None, runner=broken), 1
                )
                data = json.loads(path.read_bytes())
                data["state"] = "complete"
                goals = cap.grade(cap.load("medium"), data)
                self.assertEqual(goals["error_per_mille"], "missed")
                self.assertEqual(goals["typed_overload"], "not measured")

    def test_percentiles(self):
        for n, expected in [
            (1, (None, None, None)),
            (2, (1, None, None)),
            (20, (10, 19, None)),
            (100, (50, 95, 99)),
        ]:
            rows = [{"outcome": "completed", "ms": i} for i in range(1, n + 1)]
            stats = cap.summary(
                rows
                + [
                    {"outcome": k, "ms": 0}
                    for k in ("refused", "failed", "timed_out", "not_started")
                ]
            )
            self.assertEqual(stats["completed"], n)
            self.assertEqual(stats["started"], n + 3)
            self.assertEqual(stats["offered"], n + 4)
            self.assertEqual(tuple(stats[f"p{x}_ms"] for x in (50, 95, 99)), expected)

    def test_slow_generator(self):
        rows = []
        with patch.object(cap, "clock", side_effect=[0, 4, 4, 4, 4, 4, 4, 4, 4, 4]):
            cap.offer(rows, "solo", [0], 1, 3, lambda *_: self.fail("late start"))
        self.assertEqual([r["outcome"] for r in rows], ["not_started"] * 3)
        self.assertGreater(rows[0]["delay_ms"], 0)

    def test_outcomes(self):
        rows = []

        def request(_, i):
            raise [
                cap.Problem(503, "overloaded"),
                cap.Problem(500, "storage"),
                TimeoutError(),
            ][i]

        cap.offer(rows, "solo", [0], 3, 1, request)
        self.assertEqual(
            [r["outcome"] for r in rows], ["refused", "failed", "timed_out"]
        )

    def test_target(self):
        for url in [
            "http://example.org",
            "https://example.org",
            "http://127.0.0.1@example.org",
            "http://localhost/x",
            "file:///x",
        ]:
            with self.assertRaises(ValueError):
                cap.target(url, None)
        cap.target("https://example.org", "example.org")
        cap.target("http://[::1]:8040", None)


class StandIn:
    """A correct public response sequence with one selectable wrong behavior."""

    def __init__(self, fault=None):
        self.fault = fault
        self.claims = []
        self.revoked = False
        self.changed = False
        self.records = [{"request_id": "r", "uid": "reader", "status": 200}]

    def call(self, actor, path, body=None, **kwargs):
        if path == "/v1.2/search":
            if (
                self.revoked
                and actor == ("temporary", "c0-revoked", 0)
                and self.fault != "revocation"
            ):
                raise cap.Problem(401, "token-revoked")
            col = body["collection"]
            if actor == "foreign" and self.fault != "tenant":
                raise cap.Problem(404, "not-found")
            if actor == "reader" and col == "c1" and self.fault != "user":
                raise cap.Problem(404, "not-found")
            old = body.get("index_version") == "old"
            n = 1 if col == "c1" else 2 if self.changed and not old else 0
            if old and self.fault == "pin":
                n = 2
            return result(
                n, col, "new" if self.changed and not old else "old", self.fault
            )
        if path == "/v1/access-tokens":
            return {"token": "temporary", "jti": "test"}
        if path.endswith("/revoke"):
            self.revoked = True
            return {}
        if path == "/v1/versions":
            return {"version_id": "v"}
        if path.endswith("/claims"):
            claim = dict(
                body,
                id=str(len(self.claims)),
                seq=len(self.claims) + 1,
                status="accepted",
                provenance="witnessed",
            )
            if self.fault == "claim":
                del claim["provenance"]
            self.claims.append(claim)
            return {"claim": claim, "head_seq": len(self.claims)}
        if "/facts" in path:
            facts = self.claims[:1] if "?" in path else self.claims[:]
            if self.fault == "history" and len(self.claims) > 1:
                facts = facts[1:]
            return {"facts": facts}
        if path.startswith("/v1/reports/audit"):
            return {
                "entries": [] if self.fault == "audit" else self.records,
                "next_before": None,
            }
        raise AssertionError(path)


def result(n, col, version, fault):
    data = cap.document(1, n)
    hit = {
        "source_id": str(n),
        "source_path": f"{col}/{n}.txt",
        "source_content_hash": cap.sha(data),
        "chunk_id": f"chunk{n}",
        "text": data.split(b"\n\n")[0].decode(),
    }
    envelope = {
        "chunk_ids": [hit["chunk_id"]],
        "source_paths": [hit["source_path"]],
        "source_content_hashes": [hit["source_content_hash"]],
        "source_ids": [hit["source_id"]],
    }
    envelope.update(index_version=version, event_watermark=0)
    if fault == "provenance":
        envelope["chunk_ids"] = []
    return {"hits": [hit], "envelope": envelope}


class Governance(unittest.TestCase):
    def exercise(self, fault):
        server = StandIn(fault)
        tenant = cap.Tenant(
            server.call, ("rw", "writer", 0), "mgmt", ["c0", "c1"], ["reader"], 1
        )
        tenant.sources = {
            f"c{n % 2}/{n}.txt": (str(n), cap.sha(cap.document(1, n))) for n in range(3)
        }
        before = tenant.search("reader", "c0")
        server.changed = True
        tenant.controls("foreign", before)
        cap.audit(server.call, "mgmt", {"r": ("reader", 200)}, wait=0)

    def test_correct(self):
        self.exercise(None)

    def test_one_wrong_result_at_a_time(self):
        for rule in (
            "user",
            "tenant",
            "revocation",
            "pin",
            "history",
            "claim",
            "provenance",
            "audit",
        ):
            with self.subTest(rule=rule), self.assertRaisesRegex(cap.Broken, rule):
                self.exercise(rule)


class Receipts(unittest.TestCase):
    def test_cold_and_warm_are_separate_and_require_a_new_process(self):
        for previous, current, exit_code in [(11, 11, 1), (11, 12, 0)]:
            with self.subTest(current=current), tempfile.TemporaryDirectory() as tmp:

                def run(case, args, data, previous=previous, current=current):
                    data["temperature"] = {
                        "previous_pid": previous,
                        "pid": current,
                        "cold": [90, 100],
                        "warm": [4, 6],
                    }

                path = Path(tmp) / "result.json"
                self.assertEqual(
                    cap.record(path, cap.load("smoke"), None, runner=run), exit_code
                )
                result = json.loads(path.read_bytes())
                if exit_code == 0:
                    self.assertIn("cold", result["phases"])
                    self.assertEqual(result["phases"]["cold"]["p50_ms"], 90)
                    self.assertEqual(result["phases"]["warm"]["p50_ms"], 4)
                    self.assertIsNone(result["summary"]["p50_ms"])
                    self.assertNotIn("cold and warm comparison", result["not_run"])

    def test_suite_cannot_omit_phases(self):
        def missing(case, args, data):
            data["procedure"] = "local suite"

        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "result.json"
            self.assertEqual(
                cap.record(path, cap.load("smoke"), None, runner=missing), 1
            )
            self.assertEqual(json.loads(path.read_bytes())["failure"], "missing phase")

    def test_shared_run_states_it_is_not_a_capacity_result(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(cap, "execute"):
            path = Path(tmp) / "result.json"
            self.assertEqual(cap.record(path, cap.load("smoke"), None), 0)
            report = json.loads(path.read_bytes())
            self.assertIn("capacity_number", report)
            self.assertIsNone(report["capacity_number"])
            self.assertEqual(
                report["capacity_statement"], "this run is not a capacity result"
            )
            self.assertTrue(report["unmeasured"])

    def test_false_capacity_or_missing_limitations_fail(self):
        for change in (
            {"capacity_number": 1},
            {"capacity_statement": ""},
            {"unmeasured": []},
        ):

            def wrong(case, args, data, change=change):
                data.update(change)

            with self.subTest(change=change), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "result.json"
                with patch.object(cap, "execute", side_effect=wrong):
                    self.assertEqual(cap.record(path, cap.load("smoke"), None), 1)

    def test_interrupted(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "result.json"
            with patch.object(cap, "execute", side_effect=KeyboardInterrupt):
                self.assertEqual(cap.record(path, cap.load("smoke"), None), 3)
            report = json.loads(path.read_bytes())
            self.assertEqual(report["state"], "interrupted")
            self.assertFalse(report["objectives"])
            with self.assertRaises(FileExistsError):
                cap.record(path, cap.load("smoke"), None)

    def test_failure_is_fatal(self):
        for rule in (
            "user",
            "tenant",
            "revocation",
            "pin",
            "history",
            "claim",
            "provenance",
            "audit",
        ):
            with self.subTest(rule=rule), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "result.json"
                with patch.object(
                    cap,
                    "execute",
                    side_effect=lambda *_, rule=rule: Governance().exercise(rule),
                ):
                    self.assertEqual(cap.record(path, cap.load("smoke"), None), 1)
                self.assertEqual(json.loads(path.read_bytes())["failure"], rule)

    def test_objectives(self):
        case = cap.load("medium")
        data = {
            "raw": [
                {"ms": 20, "outcome": "completed", "phase": "mixed", "tenant": 0}
                for _ in range(100)
            ],
            "freshness_ms": 300001,
            "neighbor_ratios": [1.1, 1.6],
            "state": "complete",
        }
        goals = cap.grade(case, data)
        self.assertEqual(goals["freshness_ms"], "missed")
        self.assertEqual(goals["neighbor_ratio"], "missed")
        self.assertEqual(goals["p99_ms"], "met")
        self.assertEqual(goals["typed_overload"], "not measured")
        data["raw"][0].update(outcome="failed", status=503)
        goals = cap.grade(case, data)
        self.assertEqual(goals["p99_ms"], "not measured")
        self.assertEqual(goals["typed_overload"], "missed")
        self.assertEqual(goals["error_per_mille"], "missed")

    def test_smoke_refusal(self):
        for outcome, code in (("refused", 0), ("failed", 1), ("timed_out", 1)):
            with tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp) / "result.json"

                def sample(case, args, data, outcome=outcome):
                    data["raw"].append({"outcome": outcome, "ms": 1, "status": 503})

                with patch.object(cap, "execute", side_effect=sample):
                    self.assertEqual(cap.record(path, cap.load("smoke"), None), code)
                info = json.loads(path.read_bytes())
                self.assertEqual(info["summary"][outcome], 1)
                self.assertEqual(info["state"], "failed" if code else "complete")


class Integrity(unittest.TestCase):
    def test_typed_problem(self):
        for body, expected in [
            ({"type": "overloaded", "status": 503}, False),
            (
                {"type": "https://munarium.ioka.io/problems/overloaded", "status": 503},
                True,
            ),
            (
                {"type": "https://munarium.ioka.io/problems/overloaded", "status": 500},
                False,
            ),
        ]:
            self.assertEqual(
                cap.problem_slug(503, body, "application/problem+json") == "overloaded",
                expected,
            )

    def test_counter_loss(self):
        for key in ("interactions_dropped_total", "interactions_insert_failures_total"):
            start = {
                "interactions_dropped_total": 0,
                "interactions_insert_failures_total": 0,
            }
            with self.assertRaisesRegex(cap.Broken, "audit"):
                cap.check_loss(start, dict(start, **{key: 1}))

    def test_page_and_attribution(self):
        rows = {"r": ("owner", 200)}

        def reply(actor, path):
            if "before=" not in path:
                return {"entries": [{"request_id": "other"}], "next_before": "next"}
            return {"entries": [{"request_id": "r", "uid": "owner", "status": 200}]}

        self.assertEqual(cap.audit(reply, None, rows, 0), 1)
        with self.assertRaisesRegex(cap.Broken, "audit"):
            cap.audit(reply, None, {"r": ("other", 200)}, 0)

    def test_reference_distribution(self):
        for label in ("smoke", "small", "medium", "large"):
            case = cap.load(label)
            users = cap.user_counts(case)
            self.assertEqual(sum(users), case["users"])
            self.assertTrue(all(0 < n <= case["seconds"] for n in users[1:]))
            self.assertLessEqual(
                users[0], (case["rps"] - case["tenants"] + 1) * case["seconds"]
            )

    def test_secrets_stay_out(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "result.json"
            with patch.object(
                cap, "execute", side_effect=ValueError("private credential")
            ):
                self.assertEqual(cap.record(path, cap.load("smoke"), None), 1)
            self.assertNotIn(b"private credential", path.read_bytes())

    def test_session_closed_on_error(self):
        closed = []

        def call(actor, path, body):
            if path.endswith("/sessions"):
                return {"session_id": "created"}
            if path.endswith("/turns"):
                raise TimeoutError()
            closed.append(path)

        t = cap.Tenant(call, "rw", "mgmt", ["a", "b"], ["reader"], 1)
        with self.assertRaises(TimeoutError):
            t.answer(None)
        self.assertEqual(closed, ["/v1/sessions/created/close"])

    def test_delayed_generator_cannot_meet_objectives(self):
        case = cap.load("small")
        raw = [{"phase": "mixed", "ms": 10, "outcome": "completed"} for _ in range(100)]
        raw.append({"phase": "mixed", "outcome": "not_started"})
        result = cap.grade(case, {"raw": raw, "state": "complete"})
        self.assertEqual(result["p95_ms"], "not measured")
        self.assertEqual(result["p99_ms"], "not measured")
