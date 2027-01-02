# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the Server limits mode of capacity_suite."""

import re
import unittest
from pathlib import Path

import capacity as cap
import capacity_suite as suite


def registry():
    source = Path(__file__).parents[1] / "src/munarium-limits/src/lib.rs"
    table = source.read_text(encoding="utf-8").split("\nlimits! {")[1].split("}")[0]
    rows = re.findall(r'\b\w+,\s*"([\w.]+)",\s*"[\w ]+",', table)
    # Fail closed on an unfamiliar declaration, including an added row.
    assert len(rows) == table.count(";") and len(set(rows)) == len(rows)
    return rows


class Inventory(unittest.TestCase):
    def test_every_definition_has_a_case_or_reason(self):
        names = registry()
        self.assertTrue(hasattr(suite, "limits"), "missing limits case table")
        suite.limits.check_names(names)
        self.assertEqual(set(names), set(suite.limits.snapshot()))
        with self.assertRaisesRegex(cap.Broken, "future.new_limit"):
            suite.limits.check_names(names + ["future.new_limit"])
        for drift in (
            names[1:],
            names + ["future"],
            names[:-1] + ["renamed"],
            names * 2,
        ):
            with self.assertRaises(cap.Broken):
                suite.limits.check_names(drift)
        for name, case in suite.limits.CASES.items():
            self.assertTrue(case["action"])
            self.assertTrue(case.get("slug") or case.get("reason"), name)
        self.assertEqual(set(suite.limits.OPEN), {"114", "0127", "0128"})

    def test_handwritten_refusals(self):
        self.assertTrue(hasattr(suite, "limits"), "missing refusal expectations")
        for name, slug in (
            ("request.bytes", "invalid-input"),
            ("question.bytes", "invalid-input"),
            ("evidence.seal_bytes", "result-too-large"),
            ("request.memory_bytes", "overloaded"),
            ("report.console_rows", "invalid-input"),
            ("quota.requests_per_minute", "quota-exceeded"),
        ):
            self.assertEqual(suite.limits.CASES[name]["slug"], slug)

    def test_effective_bounds_and_one_highest(self):
        self.assertTrue(hasattr(suite, "limits"), "missing profile selection")
        rows = [
            {"name": "evidence.rows", "default": 7, "value": 7, "maximum": 13},
            {"name": "report.rows", "default": 3, "value": 3, "maximum": 31},
            {"name": "ocr.pages", "default": 73, "value": 73, "maximum": 73},
            {
                "name": "request.memory_bytes",
                "default": 500,
                "value": 500,
                "maximum": None,
            },
        ]
        choose = suite.limits.select
        plan = choose(rows, "highest", "report.rows")
        self.assertEqual(plan["report.rows"]["selected"], 31)
        self.assertEqual(plan["report.rows"]["above"], 32)
        self.assertEqual(plan["evidence.rows"]["selected"], 7)
        self.assertIsNone(plan["request.memory_bytes"]["above"])
        self.assertEqual(choose(rows, "default", None)["report.rows"]["selected"], 3)
        for size, key in (
            ("highest", None),
            ("highest", "request.memory_bytes"),
            ("upgrade", None),
            ("default", "report.rows"),
        ):
            with self.assertRaises(cap.Broken):
                choose(rows, size, key)
        rows[2].update(source="upgrade", value=50, maximum=50)
        with self.assertRaises(cap.Broken):
            choose(rows, "default", None)
        self.assertEqual(choose(rows, "upgrade", None)["ocr.pages"]["selected"], 50)


class Windows(unittest.TestCase):
    def test_concurrent_requests_and_typed_refusals(self):
        import threading
        import time

        self.assertTrue(hasattr(suite, "limits"), "missing mixed window")
        gate = threading.Barrier(5, timeout=2)
        seen = threading.local()

        def job():
            if not getattr(seen, "started", False):
                seen.started = True
                gate.wait()
            time.sleep(0.002)

        def heavy():
            job()
            raise cap.Problem(503, "overloaded")

        rows = suite.limits.window([heavy, job], job, job, job, 0.12, 0.005)
        self.assertEqual(set(rows), {"large", "small", "health", "neighbor"})
        self.assertTrue(any(r["outcome"] == "refused" for r in rows["large"]))
        self.assertTrue(
            all(
                any(r["outcome"] == "completed" for r in lane) for lane in rows.values()
            )
        )
        for status, slug in ((503, ""), (429, "overloaded"), (503, "other")):

            def wrong(status=status, slug=slug):
                raise cap.Problem(status, slug)

            row = suite.limits.sample(wrong)
            self.assertEqual(row["outcome"], "failed")
            self.assertTrue(row["wrong_refusal"])

    def test_thresholds_and_missing_observations(self):
        self.assertTrue(hasattr(suite, "limits"), "missing load checks")
        check = suite.limits.evaluate

        def samples(n, ms):
            return [{"outcome": "completed", "ms": ms} for _ in range(n)]

        rows = {
            "large": samples(940, 30),
            "small": samples(20, 20),
            "neighbor": samples(20, 15),
            "health": samples(20, 1000),
        }
        baseline = samples(20, 10)

        def passed(**changes):
            return check(baseline, dict(rows, **changes))["met"]

        self.assertTrue(passed())
        self.assertFalse(passed(neighbor=samples(20, 15.01)))
        self.assertFalse(passed(neighbor=samples(19, 10)))
        self.assertFalse(passed(health=samples(20, 1001)))
        self.assertFalse(passed(small=[]))
        self.assertFalse(passed(large=[{"outcome": "refused", "ms": 1}] * 20))
        rows["large"][0].update(outcome="failed")
        self.assertTrue(passed())
        self.assertFalse(passed(large=rows["large"][:-1]))
        rows["large"][1].update(outcome="failed")
        self.assertFalse(passed())
        rows["large"][1].update(outcome="completed")
        rows["large"][0]["wrong_refusal"] = True
        self.assertFalse(passed())
        rows["large"][0].update(wrong_refusal=False, incorrect=True)
        self.assertFalse(passed())

    def test_memory_difference_and_owner(self):
        self.assertTrue(hasattr(suite, "limits"), "missing process peak check")
        for peak in (159, 160, 161):
            seen = suite.limits.memory(
                rest=40, peak=peak, pool=100, working=5, clients=4
            )
            self.assertEqual(seen["bound"], 160)
            self.assertEqual(seen["excess"], max(0, peak - 160))
            self.assertEqual(seen["met"], peak <= 160)
            if peak > 160:
                self.assertTrue(seen["likely_owner"])


class Procedure(unittest.TestCase):
    def test_busy_receipt_and_profile(self):
        self.assertTrue(hasattr(suite, "limits"), "missing trial receipt")
        for short, load in [(True, "quiet"), (False, "shared"), (False, "unknown")]:
            p = suite.limits.profile(short, load)
            self.assertEqual(p["classification"], "trial")
            self.assertEqual(p["other_load"], load)
            self.assertEqual(p["targets"]["health_ms"], 1000)
            self.assertEqual(p["targets"]["neighbor_ratio"], 1.5)
            self.assertEqual(p["targets"]["error_per_mille"], 1)
            self.assertEqual(p["targets"]["incorrect"], 0)
            self.assertIn("proposed", p["targets"]["memory"])
        self.assertEqual(suite.limits.profile(False, "quiet")["seconds"], 120)

    def test_interrupted_upload_requires_absence_and_exact_retry(self):
        from unittest.mock import Mock

        self.assertTrue(hasattr(suite, "limits"), "missing upload recovery check")
        missing = cap.Problem(404, "not-found")
        for response in (
            [missing, missing, True],
            [missing, True, True],
            [missing, missing, False],
            [missing, missing, {"partial": True}],
            [missing, cap.Problem(404, ""), True],
        ):
            read = Mock(side_effect=response)
            send = Mock()
            if response[1] is missing and response[2] is True:
                suite.limits.recover(read, send)
                self.assertEqual(
                    [c.args for c in send.call_args_list], [(True,), (False,)]
                )
                self.assertEqual(read.call_count, 3)
            else:
                with self.assertRaises((cap.Problem, cap.Broken)):
                    suite.limits.recover(read, send)

    def test_synthetic_documents(self):
        import zipfile
        from io import BytesIO
        from xml.etree import ElementTree

        self.assertTrue(hasattr(suite, "limits"), "missing generated mix")
        mix = suite.limits.documents(731, True)
        self.assertEqual(mix, suite.limits.documents(731, True))
        self.assertNotEqual(mix, suite.limits.documents(732, True))
        self.assertEqual(
            set(mix), {"scan.pdf", "text.pdf", "ledger.xlsx", "brief.docx"}
        )
        for filename, member in (
            ("ledger.xlsx", "xl/worksheets/sheet1.xml"),
            ("brief.docx", "word/document.xml"),
        ):
            with zipfile.ZipFile(BytesIO(mix[filename])) as archive:
                root = ElementTree.fromstring(archive.read(member))
                if filename.endswith("xlsx"):
                    self.assertEqual(len(root.findall(".//{*}c")), 1000)
                else:
                    self.assertEqual(
                        sum(len(t.text.encode()) for t in root.findall(".//{*}t")),
                        50000,
                    )
        self.assertEqual(mix["scan.pdf"].count(b"/Type /Page "), 3)
        self.assertEqual(mix["text.pdf"].count(b"/Type /Page "), 10)
        self.assertIn(b"/Subtype /Image", mix["scan.pdf"])
        self.assertIn(b" Tj", mix["text.pdf"])
        for filename in ("scan.pdf", "text.pdf"):
            pdf = mix[filename]
            offset = int(pdf.split(b"startxref\n")[-1].splitlines()[0])
            self.assertTrue(pdf[offset:].startswith(b"xref"))

    def test_no_provider_port(self):
        import os
        from unittest.mock import patch

        with (
            patch.dict(
                os.environ,
                {"CAPACITY_SERVER_DATABASE_URL": "postgresql://127.0.0.1:11434/demo"},
            ),
            self.assertRaises(cap.Broken),
        ):
            suite.database("CAPACITY_SERVER_DATABASE_URL")

    def test_refusal_requires_slug_and_exact_limit(self):
        self.assertTrue(hasattr(suite, "limits"), "missing named refusal check")
        name = "question.bytes"
        for status, slug, detail in (
            (400, "other", name),
            (403, "invalid-input", name),
            (400, "invalid-input", name + "_other"),
        ):
            with self.assertRaises(cap.Broken):
                suite.limits.named_refusal(name, status, slug, detail)
        suite.limits.named_refusal(
            name, 400, "invalid-input", name + " limit 100 bytes"
        )

    def test_windows_preserve_actual_overlap(self):
        self.assertTrue(hasattr(suite, "limits"), "missing time coverage")
        row = {"ms": 10, "outcome": "completed", "start_ms": 0}
        lanes = {name: [row] * 20 for name in ("large", "health", "small", "neighbor")}
        lanes["large"] = [dict(row, start_ms=11)]
        self.assertFalse(suite.limits.evaluate([row] * 20, lanes)["met"])

    def test_failed_procedure_is_a_trial_with_safe_partial_receipt(self):
        import json
        import tempfile
        from types import SimpleNamespace

        self.assertTrue(hasattr(suite, "limits"), "missing limits receipts")
        with tempfile.TemporaryDirectory() as root:
            args = SimpleNamespace(
                output=Path(root) / "trial.json",
                full=False,
                other_load="shared",
                size="default",
                highest=None,
                cpus=4,
                memory_mib=8192,
                postgres=16,
            )

            def fail(args, data):
                data["stage"] = "settings"
                raise ValueError("do not record this")

            self.assertEqual(suite.limits.record(args, fail), 1)
            raw = args.output.read_bytes()
            self.assertNotIn(b"do not record this", raw)
            data = json.loads(raw)
            self.assertEqual(data["state"], "failed")
            self.assertEqual(data["profile"]["classification"], "trial")
            self.assertEqual(
                data["id"],
                cap.sha(cap.canonical({k: v for k, v in data.items() if k != "id"})),
            )
            with self.assertRaises(FileExistsError):
                suite.limits.record(args, fail)


class NegativeControls(unittest.TestCase):
    def test_every_http_expectation(self):
        expected = {
            (400, "invalid-input"): """
            request.idle_seconds upload.batch_files upload.bulk_documents upload.bulk_session_documents vocabulary.groups vocabulary.phrases
            vocabulary.bytes vocabulary.generated_groups vocabulary.sample_documents
            vocabulary.document_chars vocabulary.sample_chars question.bytes query.collections
            query.passages query.context_chars query.candidates query.parallel_indexes query.output_tokens
            answer.sources answer.source_bytes tokens.turn_completion tokens.query_expansion
            tokens.complete_default tokens.healthai_probe tokens.hierarchy_classifier tokens.hierarchy_intent
            tokens.runbook_advisory tokens.authoring_assist inference.rerank_candidates
            evidence.upload_idle_seconds evidence.upload_seconds
            inference.rerank_document_bytes evidence.artifact_bytes mcp.collections mcp.list mcp.turns mcp.evidence_rows
            report.usage_rows report.console_rows report.list metadata_filter.values metadata_filter.value_bytes
            curation.text_bytes curation.record_bytes certified.answer_bytes review.page review.reason_bytes evaluation.page""",
            (
                413,
                "invalid-input",
            ): "request.small_bytes request.working_bytes request.bytes upload.bytes document.bytes evidence.request_bytes",
            (413, "result-too-large"): "evidence.seal_bytes mcp.output_bytes",
            (403, "evidence-grant-invalid"): "evidence.grant_seconds",
            (
                429,
                "quota-exceeded",
            ): "quota.ingested_bytes_per_day quota.stored_bytes quota.requests_per_minute",
            (
                502,
                "provider-error",
            ): "session.comparison_bytes answer.bytes answer.citations",
            (
                503,
                "overloaded",
            ): "audit.memory_bytes download.disk_bytes request.memory_bytes requests.ordinary requests.heavy requests.plane mcp.requests",
        }
        self.assertEqual(
            {name: pair for pair, names in expected.items() for name in names.split()},
            {
                name: (r["status"], r["slug"])
                for name, r in suite.limits.CASES.items()
                if r["slug"]
            },
        )
        for name, item in (
            ("evidence.upload_idle_seconds", "114"),
            ("evidence.upload_seconds", "114"),
        ):
            self.assertEqual(
                suite.limits.CASES[name]["reason"], suite.limits.OPEN[item]
            )

    def test_probe_checks_audit_before_stopping_the_process(self):
        from unittest.mock import Mock, call

        actions = Mock()
        actor = ("test", "orchard", 0)
        suite.limits.stop_probe(actions.server, actions.client, actor)
        self.assertEqual(
            actions.mock_calls,
            [call.client.drain(actor), call.server.close(), call.client.close()],
        )

    def test_after_probe_waits_for_fleet_and_keeps_effective_checks(self):
        from unittest.mock import Mock, patch

        current = [{"name": "vocabulary.groups", "source": "fixed"}]
        retained = [{"name": "vocabulary.groups", "source": "replica_fleet"}]
        fetch = Mock(side_effect=[retained, current])
        with patch.object(suite.limits.time, "sleep") as sleep:
            self.assertEqual(suite.limits.after_probe(fetch), current)
            sleep.assert_called_once()
        with self.assertRaisesRegex(cap.Broken, "probe heartbeat"):
            suite.limits.after_probe(lambda: retained, timeout=0)
        with self.assertRaisesRegex(cap.Broken, "unexpected effective"):
            suite.limits.select(
                [dict(current[0], value=1, default=3, maximum=3)], "default", None
            )

    def test_every_increase_has_a_load_or_reason(self):
        higher = {
            k
            for k, v in suite.limits.snapshot().items()
            if v["maximum"] is not None and v["maximum"] > v["default"]
        }
        active = set(suite.limits.HIGHEST)
        excluded = suite.limits.PLAN_ONLY
        self.assertFalse(active & set(excluded))
        self.assertEqual(higher, active | set(excluded))
        self.assertTrue(all(excluded.values()))

    def test_effective_worker_and_mcp_values(self):
        rows = [
            {
                "name": "ocr.pages",
                "source": "upgrade",
                "value": 50,
                "default": 1000,
                "maximum": 50,
            },
            {"name": "pdf.workers", "value": 5, "default": 5, "maximum": 64},
            {
                "name": "mcp.requests",
                "source": "ordinary_slots",
                "value": 3,
                "default": 0,
                "maximum": 100000,
            },
            {"name": "requests.ordinary", "value": 4, "default": 4, "maximum": None},
        ]
        with self.assertRaisesRegex(cap.Broken, "pdf.workers"):
            suite.limits.select(rows, "upgrade", None)
        rows[1]["value"] = 2
        with self.assertRaisesRegex(cap.Broken, "mcp.requests"):
            suite.limits.select(rows, "upgrade", None)
        rows[2]["value"] = 2
        suite.limits.select(rows, "upgrade", None)

    def test_memory_owner_uses_first_excess_and_pool_peak(self):
        counters = {"munarium_request_memory_peak_bytes": 65}
        m = suite.limits.memory(
            40, 200, 100, 5, 4, counters, {"setup": 50, "builds": 200}
        )
        self.assertEqual(m["first_window_over_bound"], "builds")
        self.assertEqual(m["outside_pool_lower_bound"], 95)
        self.assertIn("build", m["likely_owner"])

    def test_trial_only_and_mix(self):
        p = suite.limits.profile(False, "quiet")
        self.assertEqual(
            (p["scan_pages"], p["cells"], p["word_bytes"], p["text_pages"]),
            (300, 1000000, 50000000, 1000),
        )
        self.assertEqual(p["classification"], "trial")

    def test_settings_must_match(self):
        rows = [
            {"name": k, "source": "default", "value": 10, "default": 10, "maximum": 20}
            for k in (
                "ocr.pages",
                "extraction.text_bytes",
                "extraction.coordinate_bytes",
                "session.context_chars",
            )
        ]
        rows[-1]["value"] = 11
        with self.assertRaises(cap.Broken):
            suite.limits.select(rows, "default", None)
        rows[-1]["value"] = 10
        rows[0].update(value=50, source="upgrade")
        with self.assertRaises(cap.Broken):
            suite.limits.select(rows, "upgrade", None)
        for row, retained in zip(rows[1:3], [16777216, 1048576]):
            row.update(value=retained, source="upgrade")
        plan = suite.limits.select(rows, "upgrade", None)
        self.assertEqual(plan["extraction.text_bytes"]["selected"], 16777216)

    def test_recovery_rejects_wrong_bytes(self):
        from unittest.mock import Mock, patch

        body = b"Orchard 731\n" * 300000
        for key, bad in (("content_hash", "wrong"), ("bytes_len", 0)):
            row = {
                "source_id": "src-" + cap.sha(b"demo/recovery/cedar.txt")[:16],
                "filename": "recovery/cedar.txt",
                "content_hash": cap.sha(body),
                "bytes_len": len(body),
            }
            row[key] = bad
            tenant = Mock()
            tenant.call.side_effect = [
                cap.Problem(404, "not-found"),
                cap.Problem(404, "not-found"),
                row,
            ]
            with (
                patch.object(suite.limits, "upload") as send,
                self.assertRaisesRegex(cap.Broken, "source retry differs"),
            ):
                suite.limits.recovery(
                    None, tenant, "demo", {"seed": 731, "short": True}
                )
            self.assertEqual(
                send.call_args_list[0].args[:-1], send.call_args_list[1].args[:-1]
            )

    def test_repeated_highest_is_rejected_before_startup(self):
        import contextlib
        import io
        from unittest.mock import patch

        argv = [
            "capacity_suite.py",
            "limits",
            "--size",
            "highest",
            "--highest",
            "report.rows",
            "--highest",
            "evidence.rows",
            "--cpus",
            "1",
            "--memory-mib",
            "1",
            "--postgres",
            "16",
            "--output",
            "unused",
            "--server",
            "unused",
        ]
        with (
            patch("sys.argv", argv),
            patch.object(suite.limits, "record") as runner,
            contextlib.redirect_stderr(io.StringIO()),
            self.assertRaises(SystemExit) as error,
        ):
            suite.main()
        self.assertEqual(error.exception.code, 2)
        runner.assert_not_called()

    def test_observation_must_include_every_large_worker(self):
        good = {"outcome": "completed", "ms": 10}
        lanes = {k: [good] * 20 for k in ("large", "neighbor", "small", "health")}
        lanes["large"] = [dict(good, worker=0)] * 20 + [
            dict(good, worker=1, outcome="refused")
        ]
        self.assertFalse(suite.limits.evaluate([good] * 20, lanes)["met"])

    def test_refusal_does_not_record_reply_text(self):
        def wrong():
            raise cap.Problem(502, "provider-error", "private answer text")

        data = {"boundaries": {}}
        with self.assertRaises(cap.Broken):
            suite.limits.boundary(data, "session.comparison_bytes", wrong)
        self.assertNotIn("private answer", str(data))

    def test_document_pressure_uses_distinct_paths_and_same_bytes(self):
        from unittest.mock import patch

        with patch.object(suite.limits, "upload") as send:
            task = suite.limits.document_worker(None, None, "demo", "scan.pdf", b"scan")
            task()
            task()
        self.assertEqual([c.args[-1] for c in send.call_args_list], [b"scan", b"scan"])
        self.assertNotEqual(
            send.call_args_list[0].args[-2], send.call_args_list[1].args[-2]
        )

    def test_build_must_commit_a_new_version(self):
        from unittest.mock import Mock

        tenant = Mock(cols=["cedar"], seed=1)

        def call(actor, path, body):
            if path == "/v1/collections":
                return {"id": "collection"}
            if path == "/v1/ingest":
                return {"bound_to": ["cedarbuild"], "sha256": body["sha256"]}
            return {
                "state": "succeeded",
                "result": {"index_version_id": "version", "committed": False},
            }

        tenant.call.side_effect = call
        build = suite.limits.prepare_build(tenant, {})
        with self.assertRaisesRegex(cap.Broken, "direct build"):
            build()

    def test_exact_provider_boundary(self):
        name = "session.comparison_bytes"
        detail = "provider error: session.comparison_bytes limit 37 bytes, received 38 (fixed in Server)"
        data = {"cases": {name: {"selected": 37}}, "boundaries": {}}

        def refuse():
            raise cap.Problem(502, "provider-error", message)

        for message in (detail + " reply", detail.replace("38", "39")):
            with self.assertRaises(cap.Broken):
                suite.limits.boundary(data, name, refuse)
        message = detail
        suite.limits.boundary(data, name, refuse)
        self.assertEqual(data["boundaries"][name]["accepted_bytes"], 37)
        self.assertEqual(data["boundaries"][name]["refused_bytes"], 38)

    def test_windows_observe_server_process(self):
        import os

        rest, peak = suite.limits.rss(os.getpid())
        self.assertGreater(rest, 0)
        self.assertGreaterEqual(peak, rest)

    def test_records_background_activity_without_process_names(self):
        import time

        start = suite.limits.host_cpu()
        time.sleep(0.1)
        result = suite.limits.host_busy(start, suite.limits.host_cpu())
        self.assertTrue(0 <= result <= 100)
        self.assertEqual(suite.limits.host_busy((100, 50), (140, 60)), 75)
        self.assertIsNone(suite.limits.host_busy((100, 50), (100, 50)))


class Manifest(unittest.TestCase):
    def test_declared_limit_and_replayed_part(self):
        from unittest.mock import Mock

        tenant = Mock()
        opened = {
            "bulk_id": "large",
            "status": "collecting",
            "total": 100,
            "received": 0,
        }
        refused = cap.Problem(
            400, "invalid-input", "upload.bulk_session_documents limit 100"
        )
        first = {"received": 1}
        tenant.call.side_effect = [
            opened,
            {},
            refused,
            {"bulk_id": "small"},
            first,
            first,
            {"received": 2},
            {"status": "open"},
            {"needed": ["manifest/part-1.txt", "manifest/part-2.txt"]},
            {"failed": 0, "pending": 0},
            {"status": "completed", "stored": 2},
        ]
        receipt = suite.limits.bulk_manifest(tenant, 100)
        self.assertEqual(receipt["stored"], 2)
        self.assertEqual(receipt["refused_total"], 101)
        calls = tenant.call.call_args_list
        self.assertTrue(calls[1].args[1].endswith("/large/cancel"))
        self.assertEqual(calls[2].args[2], {"total": 101})
        self.assertEqual(calls[4], calls[5])
        tenant.call.side_effect = [
            opened,
            {},
            refused,
            {"bulk_id": "small"},
            first,
            {"received": 2},
        ]
        with self.assertRaisesRegex(cap.Broken, "bulk part replay"):
            suite.limits.bulk_manifest(tenant, 100)


class Adoption(unittest.TestCase):
    def test_upgrade_previews_reject_an_incomplete_fleet(self):
        from unittest.mock import Mock, patch

        limits = suite.limits
        server = Mock(env={"MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID": "example"})
        compiled = limits.snapshot()
        old = limits.upgrade_defaults()
        growth = sum(
            compiled[k]["default"] - old[k] for k in old if k.startswith("extraction.")
        )

        def response(switch, count, refusals):
            effect = {
                "environment": "example",
                "switch": switch,
                "expected": count,
                "live": 1,
                "larger_cache": False,
                "larger_workers": False,
                "refusals": refusals,
                "replicas": [
                    {
                        "current_identity": "retained",
                        "restart_required": False,
                        "capable": True,
                        "running_larger_cache": False,
                        "running_larger_workers": False,
                    }
                ],
                "impact": {
                    "extra_bytes_per_revision": growth
                    if switch == "larger_cache"
                    else 0
                },
            }
            return Mock(stdout=cap.canonical({"result": "preview", "effect": effect}))

        cache = response("larger_cache", 1, [])
        worker = response("larger_workers", 1, [])
        missing = response(
            "larger_workers", 2, ["replica shortfall: 1 live, 2 expected"]
        )
        with patch("subprocess.run", side_effect=[cache, worker, missing]) as run:
            receipt = limits.adoption_preview(server, compiled)
        self.assertEqual(receipt["cache_growth_per_revision"], growth)
        self.assertTrue(
            all(
                c.args[0][1:3] == ["document-defaults", "preview"]
                for c in run.call_args_list
            )
        )
        with (
            patch(
                "subprocess.run",
                side_effect=[cache, worker, response("larger_workers", 2, [])],
            ),
            self.assertRaisesRegex(cap.Broken, "missing replica"),
        ):
            limits.adoption_preview(server, compiled)


class EvidenceUpload(unittest.TestCase):
    def test_grant_stays_pending_until_retry(self):
        from unittest.mock import Mock, patch

        limits = suite.limits
        actor = Mock()
        manifest, csv = limits.evidence_table("orchard", 1000, 732)
        refused = cap.Problem(409, "evidence-not-committed")
        sealed = {
            "state": "pending",
            "created": True,
            "evidence_id": "item",
            "grant": {"grant_id": "test"},
        }
        saved = {"state": "committed", "committed": True, "evidence_id": "item"}
        read = dict(manifest, evidence_id="item")
        actor.call.side_effect = [sealed, *([refused] * 6), saved, read]
        with patch.object(
            limits, "grant_put", side_effect=[None, 60, 540, None]
        ) as put:
            result = limits.evidence_recovery(
                None, actor, "orchard", {"seed": 731, "short": False}, {}
            )
        self.assertEqual(
            [c.args[4] for c in put.call_args_list],
            [
                "interrupt",
                "evidence.upload_idle_seconds",
                "evidence.upload_seconds",
                "retry",
            ],
        )
        self.assertEqual(len({(c.args[2], c.args[3]) for c in put.call_args_list}), 1)
        self.assertEqual(
            result,
            {
                "bytes": len(csv),
                "verified_retry": True,
                "deadlines_seconds": {
                    "evidence.upload_idle_seconds": 60,
                    "evidence.upload_seconds": 540,
                },
            },
        )
        for replies, reason in [
            ([saved], "partial evidence committed"),
            ([refused, read], "partial evidence readable"),
            ([refused, refused, saved, dict(read, artifact_hash="wrong")], "digest"),
        ]:
            actor.call.side_effect = [sealed, *replies]
            with (
                patch.object(limits, "grant_put"),
                self.assertRaisesRegex(cap.Broken, reason),
            ):
                limits.evidence_recovery(
                    None, actor, "orchard", {"seed": 731, "short": True}, {}
                )
