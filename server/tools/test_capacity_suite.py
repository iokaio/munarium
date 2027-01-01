# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the managed local capacity procedure."""

import copy
import os
import unittest
from unittest.mock import Mock, patch

import capacity as cap
import capacity_suite as suite


class LocalOnly(unittest.TestCase):
    def test_component_totals_are_distinct_and_bound_to_fixture_work(self):
        def name(field):
            return f'munarium_lens_{field}_total{{stage="reranking"}}'

        lens = {
            "completed": 2,
            "signals": {
                name("admission_wait_seconds"): 0.003,
                name("execution_seconds"): 0.011,
                name("execution_batches"): 2,
                name("execution_items"): 4,
                name("execution_tokens"): 10,
                name("admission_requests"): 2,
                name("admission_expired"): 0,
            },
        }
        matrix = {
            "throttling": 4,
            "last_scan_bytes": 53,
            "signals": {
                "munarium_matrix_source_throttles_total": 4,
                'munarium_matrix_source_pass_bytes{kind="dynamodb"}': 53,
            },
        }
        suite.check_signals(lens, matrix)
        self.assertEqual((lens["queue_ms"], lens["execution_ms"]), (3, 11))
        for info in (lens, matrix):
            for key in info["signals"]:
                if "seconds" not in key:
                    with (
                        self.subTest(key),
                        patch.dict(info["signals"], {key: 99}),
                        self.assertRaises(cap.Broken),
                    ):
                        suite.check_signals(lens, matrix)
        lens["signals"] = {}
        matrix["signals"] = {}
        suite.check_signals(lens, matrix)
        self.assertIsNone(lens["queue_ms"])
        self.assertIsNone(lens["execution_ms"])

    def test_child_must_be_new_and_ready(self):
        process = suite.Process(cap.FILE, cap.FILE.parent, {})
        with (
            patch.object(suite.subprocess, "Popen"),
            patch.object(suite, "clock", side_effect=[0, 61]),
            self.assertRaisesRegex(cap.Broken, "readiness"),
        ):
            process.start(None)
        with self.assertRaisesRegex(cap.Broken, "already running"):
            process.start(None)

    def test_database_pair_must_use_one_port(self):
        for url in ("postgres://127.0.0.1:2222/mx", "postgres://127.0.0.1:1111/sv"):
            with (
                self.subTest(url=url),
                patch.dict(
                    os.environ,
                    CAPACITY_SERVER_DATABASE_URL="postgres://127.0.0.1:1111/sv",
                    CAPACITY_MATRIX_DATABASE_URL=url,
                ),
                patch.object(
                    suite, "Process", side_effect=AssertionError("unexpected child")
                ) as child,
                self.assertRaisesRegex(cap.Broken, "database pair"),
            ):
                suite.run(cap.load("smoke"), Mock(), {})
            child.assert_not_called()

    def test_database_origin(self):
        for origin in (
            "outside.invalid:1234/db",
            "127.0.0.1:1234/db?host=other",
            "127.0.0.1/db",
        ):
            with (
                self.subTest(origin=origin),
                patch.dict(os.environ, TEST="postgres://" + origin),
                self.assertRaisesRegex(cap.Broken, "local database"),
            ):
                suite.database("TEST")

    def test_child_that_exits_before_ready(self):
        child = Mock()
        child.poll.return_value = 1
        with patch.object(suite.subprocess, "Popen", return_value=child):
            process = suite.Process(cap.FILE, cap.FILE.parent, {})
            with self.assertRaisesRegex(cap.Broken, "child exited"):
                process.start(None)


class Quotas(unittest.TestCase):
    def test_storage_quota_with_a_request_id_is_not_a_minute_refusal(self):
        client = cap.Client(None, [{}])
        with patch.object(cap, "connect") as connect:
            reply = connect.return_value.getresponse.return_value
            reply.status = 429
            reply.getheader.return_value = "captured"
            reply.headers.get_content_type.return_value = "application/problem+json"
            reply.read.return_value = cap.canonical(
                {
                    "status": 429,
                    "type": "https://munarium.ioka.io/problems/quota-exceeded",
                    "quota": "stored_bytes",
                }
            )
            with self.assertRaisesRegex(cap.Broken, "quota kind"):
                client.call(("reader", "user", 0), cap.SEARCH, {})
            self.assertEqual(client.pending[0], {"captured": ("user", 429)})

    def test_only_exact_early_refusals_lack_a_request_id(self):
        cases = [
            (401, "token-revoked", cap.SEARCH, None, True),
            (401, "token-revoked", "/v1/other", None, False),
            (401, "other", cap.SEARCH, None, False),
            (429, "quota-exceeded", cap.SEARCH, "requests_per_minute", True),
            (429, "quota-exceeded", cap.SEARCH, "stored_bytes", False),
            (429, "rate-limited", cap.SEARCH, None, False),
            (200, "success", cap.SEARCH, None, False),
        ]
        for status, slug, path, quota, early in cases:
            with (
                self.subTest(slug=slug, path=path),
                patch.object(cap, "connect") as connect,
            ):
                client = cap.Client(None, [{}])
                reply = connect.return_value.getresponse.return_value
                reply.status = status
                reply.getheader.return_value = None
                reply.headers.get_content_type.return_value = "application/problem+json"
                reply.read.return_value = cap.canonical(
                    {
                        "type": "https://munarium.ioka.io/problems/" + slug,
                        "status": status,
                        "quota": quota,
                    }
                )
                with self.assertRaises(cap.Problem if early else cap.Broken):
                    client.call(("reader", "user", 0), path, {})
                self.assertEqual(sum(client.early.values()), int(early))

    def test_every_neighbor_must_keep_its_result(self):
        rows = [
            {"tenant": 0, "outcome": "quota_refused"},
            {"tenant": 1, "outcome": "completed", "ms": 4},
            {"tenant": 2, "outcome": "completed", "ms": 8},
        ]
        self.assertEqual(len(suite.check_quota(rows, 2)), 2)
        for i, kind in (
            (0, "refused"),
            (0, "completed"),
            (1, "quota_refused"),
            (2, "failed"),
        ):
            with self.subTest(index=i, kind=kind), self.assertRaises(cap.Broken):
                bad = copy.deepcopy(rows)
                bad[i]["outcome"] = kind
                suite.check_quota(bad, 2)
        with self.assertRaisesRegex(cap.Broken, "neighbor"):
            suite.check_quota(rows[:-1], 2)

    def test_compare_the_actual_result(self):
        tenant = Mock(readers=["reader"], cols=["a"])
        tenant.search.return_value = ("pin", ["another passage"])
        with self.assertRaisesRegex(cap.Broken, "changed result"):
            suite.compare_search(tenant, ("pin", ["my passage"]))

    def test_quota_changes_are_reversed_on_failure(self):
        busy = Mock(readers=["reader"], cols=["a"])
        current = {"quota": "requests_per_minute", "revision": 3, "value": None}
        for problem in ("existing", "set", "load", "clear"):
            initial = dict(current, value=1) if problem == "existing" else current
            applied = dict(current, revision=4, value=2 if problem == "set" else 0)
            cleared = dict(current, revision=5, value=1 if problem == "clear" else None)
            busy.call = Mock(side_effect=[initial, applied, cleared])
            with (
                self.subTest(problem=problem),
                patch.object(cap, "offer", return_value=1),
            ):
                with self.assertRaisesRegex(
                    cap.Broken, "busy quota" if problem == "load" else problem
                ):
                    suite.quota(cap.load("smoke"), [busy], {"phases": {}})
                if problem == "existing":
                    self.assertEqual(busy.call.call_count, 1)
                else:
                    busy.call.assert_called_with(
                        busy.manager,
                        "/v1/quotas",
                        {"quota": "requests_per_minute", "revision": 4, "clear": True},
                        method="PUT",
                    )


class Restart(unittest.TestCase):
    def test_process_and_accepted_claim_are_required(self):
        counters = {
            "interactions_dropped_total": 0,
            "interactions_insert_failures_total": 0,
        }
        tenant = Mock(cols=["a"], readers=["reader"])
        for rule in ("restart schedule", "restart process", "claim"):
            client, server = Mock(), Mock()
            server.start.return_value = server.child.pid
            client.call.side_effect = [
                {"version_id": "v"},
                {"claim": {"status": "disputed"}},
            ]

            def offer(rows, phase, sequence, rate, seconds, send, rule=rule):
                if rule == "claim":
                    send(0, 0)
                return 1

            with (
                self.subTest(rule=rule),
                patch.object(suite, "threading") as threads,
                patch.object(suite, "time"),
                patch.object(cap, "offer", side_effect=offer),
                patch.object(cap, "counters", return_value=counters),
                self.assertRaisesRegex(cap.Broken, rule),
            ):
                threads.Event.return_value.wait.return_value = (
                    rule != "restart schedule"
                )
                suite.restart(
                    server,
                    client,
                    None,
                    tenant,
                    {"phases": {}, "cold_counters": counters},
                )

    def test_process_died_after_cold_search(self):
        counters = {
            "interactions_dropped_total": 0,
            "interactions_insert_failures_total": 0,
        }
        tenant = Mock(cols=["a"], readers=["reader"])
        server = Mock()
        server.child.poll.return_value = 1
        with (
            patch.object(suite, "components"),
            patch.object(suite, "quota"),
            patch.object(cap, "counters", return_value=counters),
            self.assertRaisesRegex(cap.Broken, "temperature process"),
        ):
            suite.extra_phases(
                cap.load("smoke"),
                Mock(ops="http://127.0.0.1"),
                {"not_run": ["quota"], "counters_after": counters},
                None,
                server,
                Mock(),
                [tenant],
                None,
                None,
            )

    def test_temperature_requires_a_pair_for_every_tenant(self):
        for cold, warm in [([], []), ([1], [2]), ([1, 2], [3]), ([1, 2], [3, -1])]:
            with self.subTest(cold=cold, warm=warm), self.assertRaises(cap.Broken):
                cap.temperatures(
                    {
                        "workload": cap.load("smoke"),
                        "temperature": {
                            "pid": 2,
                            "previous_pid": 1,
                            "cold": cold,
                            "warm": warm,
                        },
                        "not_run": ["cold and warm comparison"],
                        "phases": {},
                    }
                )

    def test_answer_after_restart_checks_a_new_completion(self):
        fixture = Mock(answer="cedar", times=[2])
        tenant = cap.Tenant(Mock(), "rw", "mgmt", ["a", "b"], ["reader"], 1)
        tenant.verify = Mock()

        def call(actor, path, body):
            if path.endswith("/sessions"):
                return {"session_id": "test"}
            if path.endswith("/turns"):
                fixture.times.append(3)
                return {
                    "collections_searched": ["a"],
                    "skipped": [],
                    "envelopes": [{"collection": "a", "envelope": {}}],
                    "hits": [{"collection": "a"}],
                    "completion": {"text": "cedar", "model": "orchard"},
                }

        tenant.call = call
        self.assertEqual(tenant.answer(fixture)["fixture_ms"], 3)
        fixture.answer = "pear"
        with self.assertRaisesRegex(cap.Broken, "answer"):
            tenant.answer(fixture)

    def test_observation_reset_retries_once_without_replaying_writes(self):
        info = {}
        read = Mock(side_effect=[ConnectionResetError(), ["claim"]])
        self.assertEqual(suite.observe(info, read), ["claim"])
        self.assertEqual(info["observation_resets"], 1)
        failed = Mock(side_effect=ConnectionResetError())
        with self.assertRaises(ConnectionResetError):
            suite.observe(info, failed)
        self.assertEqual(failed.call_count, 2)

    def test_only_typed_write_conflicts_are_refusals(self):
        rows = []

        def request(_, i):
            raise cap.Problem(409, ("head-conflict", "other")[i])

        cap.offer(rows, "restart", [0], 2, 1, request)
        self.assertEqual([r["outcome"] for r in rows], ["refused", "failed"])
        self.assertEqual(rows[0]["slug"], "head-conflict")

    def test_restart_requires_writes_reads_and_overlap(self):
        rows = [
            {"start": t, "outcome": outcome, "op": op, "ms": 1}
            for t, outcome in [
                (1, "completed"),
                (2, "connection_error"),
                (3, "completed"),
            ]
            for op in ("write", "read")
        ]
        suite.check_window(rows, 1.5, 2.5)
        for outcome in ("completed", "refused"):
            with self.subTest(outcome=outcome), self.assertRaises(cap.Broken):
                wrong = [
                    dict(row, outcome=outcome) if row["start"] == 2 else row
                    for row in rows
                ]
                suite.check_window(wrong, 1.5, 2.5)
        with self.assertRaises(cap.Broken):
            suite.check_window(
                rows + [dict(rows[3], outcome="refused", slug="head-conflict")],
                1.5,
                2.5,
            )
        for i in range(len(rows)):
            with self.subTest(missing=i), self.assertRaises(cap.Broken):
                suite.check_window(rows[:i] + rows[i + 1 :], 1.5, 2.5)
        for kind in ("failed", "quota_refused", "timed_out", "not_started"):
            with self.subTest(kind=kind), self.assertRaises(cap.Broken):
                suite.check_window(rows + [{"outcome": kind}], 1.5, 2.5)

    def test_every_acknowledged_write_must_survive(self):
        claims = [{"id": str(i), "key": str(i), "seq": i} for i in (1, 2)]
        suite.check_written(claims, list(reversed(claims)))
        for actual in (
            [],
            claims[:1],
            [claims[0], claims[0]],
            [claims[0], dict(claims[1], seq=3)],
        ):
            with (
                self.subTest(actual=actual),
                self.assertRaisesRegex(cap.Broken, "durability"),
            ):
                suite.check_written(claims, actual)


class Components(unittest.TestCase):
    def test_each_source_must_register_and_search_must_succeed(self):
        tenant = Mock(cols=["a"], readers=["reader"])
        ready = {
            "version": "1",
            "status": "ready",
            "stages": [
                {
                    "stage": "reranking",
                    "backend": "reference",
                    "retrieval_model": False,
                    "model": suite.MODEL,
                }
            ],
        }

        def failed_read(rows, phase, sequence, rate, seconds, load):
            load(0, 0)
            rows.append({"outcome": "failed"})
            return 1

        for rule in ("matrix sources", "matrix asset", "component reads"):
            case = cap.load("small")
            if rule == "matrix sources":
                case["matrix_sources"] = 0
            responses = [
                ready,
                {"version": "1"},
                {"asset_ref": "orchard0@1", "unchanged": False},
                {"asset_ref": "orchard1@1", "unchanged": rule == "matrix asset"},
            ]
            with (
                self.subTest(rule=rule),
                patch.object(suite, "Process"),
                patch.object(suite, "source"),
                patch.object(suite, "request", side_effect=responses),
                patch.object(suite, "matrix_load"),
                patch.object(suite, "rerank"),
                patch.object(cap, "offer", side_effect=failed_read),
                self.assertRaisesRegex(cap.Broken, rule),
            ):
                suite.components(case, Mock(), None, None, tenant, {"phases": {}})

    def test_matrix_needs_actual_source_traffic_and_queue_observations(self):
        responses = [
            {"accepted": 1, "jobs": ["a"]},
            {"accepted": 1, "jobs": ["b"]},
            {
                "queues": [
                    {
                        "queue": "sync",
                        "state": "queued",
                        "count": 1,
                        "oldest_age_seconds": 2,
                    }
                ]
            },
            {
                "jobs": [
                    {"state": "failed", "attempts": 1},
                    {"state": "done", "attempts": 1},
                ]
            },
            {"runs": []},
            {"refusals": []},
        ]
        for problem in (
            "enqueue",
            "matrix page",
            "matrix timeout",
            "no queued sample",
            "throttles",
            "scans",
        ):
            fixture = Mock(throttles=4, scans=["apple"])
            pages = copy.deepcopy(responses)
            if problem == "enqueue":
                pages[1] = pages[0]
            elif problem == "matrix page":
                pages[3]["next_cursor"] = "next"
            elif problem == "matrix timeout":
                pages[3]["jobs"][0]["state"] = "running"
            elif problem == "no queued sample":
                pages[2]["queues"] = []
            elif problem == "throttles":
                fixture.throttles = 0
            else:
                fixture.scans = ["pear"]
            expected = (
                "source traffic" if problem in ("throttles", "scans") else problem
            )
            with (
                self.subTest(problem=problem),
                patch.object(suite, "clock", side_effect=[0, 100]),
                patch.object(suite, "request", side_effect=pages),
                self.assertRaisesRegex(cap.Broken, expected),
            ):
                suite.matrix_load(
                    None, {"rw": "writer", "mgmt": "manager"}, ["apple"], fixture, {}
                )

    def test_reference_lens_identity_and_output(self):
        stage = {
            "stage": "reranking",
            "backend": "reference",
            "retrieval_model": False,
            "model": "lens-reference/rerank-v1",
        }
        suite.check_lens({"status": "ready", "stages": [stage]})
        for change in (
            {"backend": "gte"},
            {"retrieval_model": True},
            {"model": "other"},
        ):
            with (
                self.subTest(change=change),
                self.assertRaisesRegex(cap.Broken, "reference"),
            ):
                suite.check_lens({"status": "ready", "stages": [dict(stage, **change)]})
        reply = {
            "model": stage["model"],
            "results": [
                {"index": 1, "relevance_score": 1.0},
                {"index": 0, "relevance_score": 0.0},
            ],
            "usage": {"total_tokens": 5},
        }
        with (
            patch.object(suite, "request", return_value=reply),
            patch.object(suite, "clock", side_effect=[3, 8]),
        ):
            self.assertEqual(
                suite.rerank(None, 1), {"driver_queue_ms": 2000, "service_ms": 5000}
            )
        for change in (
            {"model": "wrong"},
            {"results": []},
            {"usage": {"total_tokens": 0}},
        ):
            with (
                self.subTest(change=change),
                patch.object(suite, "request", return_value=dict(reply, **change)),
                self.assertRaisesRegex(cap.Broken, "rerank"),
            ):
                suite.rerank(None, 0)

    def test_queue_age_requires_an_observed_wait(self):
        row = {"queue": "sync", "state": "queued", "count": 1, "oldest_age_seconds": 0}
        self.assertEqual(suite.queue_age([row]), 0)
        self.assertIsNone(suite.queue_age([dict(row, state="done")]))
        for value in (-1, None, False):
            with (
                self.subTest(value=value),
                self.assertRaisesRegex(cap.Broken, "queue age"),
            ):
                suite.queue_age([dict(row, oldest_age_seconds=value)])

    def test_match_each_accepted_job_and_run(self):
        jobs = [
            {
                "id": "a",
                "target": "apple",
                "kind": "sync",
                "queue": "sync",
                "state": "done",
                "run_id": "x",
            },
            {
                "id": "b",
                "target": "apple",
                "kind": "sync",
                "queue": "sync",
                "state": "failed",
                "run_id": "y",
                "error_code": "source_unavailable",
            },
        ]
        runs = [
            {
                "id": "x",
                "source": "apple",
                "state": "ok",
                "records_read": 1,
                "documents_uploaded": 1,
            },
            {
                "id": "y",
                "source": "apple",
                "state": "refused",
                "refusal": "unavailable",
            },
        ]
        refusals = [{"kind": "sync", "code": "source_unavailable", "count": 1}]
        accepted = {"a": "apple", "b": "apple"}
        suite.check_jobs(accepted, "b", jobs, runs, refusals)
        for group, index, change in [
            ("jobs", 0, {"state": "running"}),
            ("jobs", 0, {"target": "pear"}),
            ("jobs", 0, {"id": "b"}),
            ("jobs", 0, {"kind": "mapping"}),
            ("jobs", 1, {"error_code": "other"}),
            ("jobs", 1, {"run_id": "x"}),
            ("runs", 0, {"source": "pear"}),
            ("runs", 0, {"documents_uploaded": 0}),
            ("runs", 1, {"state": "ok"}),
            ("refusals", 0, {"count": 0}),
        ]:
            with (
                self.subTest(group=group, change=change),
                self.assertRaises(cap.Broken),
            ):
                candidate = copy.deepcopy(
                    {"jobs": jobs, "runs": runs, "refusals": refusals}
                )
                candidate[group][index].update(change)
                suite.check_jobs(accepted, "b", **candidate)
