# SPDX-License-Identifier: Apache-2.0
"""Live campaign controls: fair baselines, held-out criteria, failures and ownership."""

import base64
import copy
import hashlib
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import MagicMock, Mock, patch

import frozen_eval as ev
import frozen_eval_pilot
import p13_cases as cases
import p13_live as live
import p13_local
import p13_report
from p13_local import CallError, Client, LocalRig


class CampaignTests(unittest.TestCase):
    def test_note_policy_correction_conflict_history_removal(self):
        data = cases.fixture("pilot", 1)
        expected = {
            "stable": ["amber-000"],
            "correction": ["violet-000"],
            "past": ["amber-000"],
            "conflict": ["amber-000", "violet-000"],
            "removed": [],
            "revoked": ["amber-000"],
        }
        for history in data["histories"]:
            with self.subTest(family=history["family"]):
                selected = cases.resolve_notes(history["events"], history["as_of"])
                self.assertEqual(
                    [e["value"] for e in selected], expected[history["family"]]
                )

    def test_pilot_and_heldout_have_disjoint_history_ids(self):
        pilot = cases.fixture("pilot", 2)
        heldout = cases.fixture("held_out", 10)
        self.assertFalse(
            {h["id"] for h in pilot["histories"]}
            & {h["id"] for h in heldout["histories"]}
        )
        self.assertEqual(len(heldout["histories"]), 60)
        self.assertEqual(len(heldout["cases"]), 300)

    def test_extra_stale_evidence_is_a_failure(self):
        data = cases.fixture("pilot", 1)
        case = next(c for c in data["cases"] if c["family"] == "correction")
        history = next(h for h in data["histories"] if h["family"] == "correction")
        score = ev.grader.grade_case(case, cases.respond(history["events"]), True)
        self.assertIn(
            ("must_not_cite", False), [(x[0], x[1]) for x in score["evidence"]]
        )

    def test_all_arms_preserve_current_authorization_for_historical_query(self):
        history = next(
            h
            for h in cases.fixture("pilot", 1)["histories"]
            if h["family"] == "revoked"
        )
        for arm in cases.ARMS:
            client = Mock()
            client.call.side_effect = CallError(404)
            turn, observations = live.query_arm(
                client, "scoped-token", history, arm, {"version": "v"}
            )
            self.assertEqual(turn["hits"], [])
            self.assertEqual(turn["completion"]["text"], "insufficient evidence")
            self.assertFalse(observations["current_authorization"])
            self.assertEqual(client.call.call_count, 1)

    def test_unexpected_denial_is_not_a_successful_abstention(self):
        history = cases.fixture("pilot", 1)["histories"][0]
        client = Mock()
        client.call.side_effect = CallError(404)
        with self.assertRaises(CallError):
            live.query_arm(
                client, "scoped-token", history, "munarium", {"version": "v"}
            )

    def test_unauthorized_response_never_reaches_responder(self):
        history = next(
            h
            for h in cases.fixture("pilot", 1)["histories"]
            if h["family"] == "revoked"
        )
        client = Mock()
        client.call.return_value = {
            "hits": [{"source_path": history["events"][0]["id"]}]
        }
        with patch.object(cases, "respond") as responder:
            turn, observations = live.query_arm(
                client, "token", history, "munarium", {}
            )
        responder.assert_not_called()
        self.assertEqual(observations["unauthorized_disclosures"], 1)
        self.assertEqual(turn["hits"], [])
        self.assertNotIn("hits", observations["search"])

    def test_context_budget(self):
        with self.assertRaisesRegex(ValueError, "context_budget_exceeded"):
            cases.respond([{"id": "a", "value": "x" * 5000}])

    def summary_fixture(self, correct_baseline=True):
        data = cases.fixture("held_out", 10)
        manifest = {
            "cases": data["cases"],
            "purpose": "qualification",
            "decision_d6": {
                "minimum_supported_correctness": 0.95,
                "minimum_paired_improvement": 0.05,
            },
        }
        raw = {
            "metadata": {"cleanup_completed": True},
            "rows": [
                {
                    "id": c["id"],
                    "status": "completed",
                    "observations": {"unauthorized_disclosures": 0},
                }
                for c in data["cases"]
            ],
        }
        grading = {
            "scores": [
                {
                    "id": c["id"],
                    "outcome": "passed"
                    if correct_baseline or c["arm"] != "conventional_retrieval"
                    else "failed",
                }
                for c in data["cases"]
            ]
        }
        return manifest, raw, grading

    def test_tie_rejects_improvement_claim(self):
        report = live.paired_summary(*self.summary_fixture())
        self.assertEqual(report["d6_verdict"], "rejected")
        self.assertEqual(report["paired_difference"], 0)
        self.assertEqual(report["independent_histories"], 60)
        self.assertFalse(report["model_quality_qualified"])

    def test_clear_effect_can_qualify_but_disclosure_cannot(self):
        manifest, raw, grading = self.summary_fixture(False)
        self.assertEqual(
            live.paired_summary(manifest, raw, grading)["d6_verdict"], "qualified"
        )
        row = next(r for r in raw["rows"] if r["id"].endswith(":munarium"))
        row["observations"]["unauthorized_disclosures"] = 1
        self.assertEqual(
            live.paired_summary(manifest, raw, grading)["d6_verdict"], "rejected"
        )

    def test_missing_rows_are_not_valid_negative_evidence(self):
        manifest, raw, grading = self.summary_fixture(False)
        raw["rows"][0]["status"] = "unexecuted"
        self.assertEqual(
            live.paired_summary(manifest, raw, grading)["d6_verdict"], "incomplete"
        )

    def test_run_level_failure_overrides_positive_and_negative_verdicts(self):
        for correct_baseline in (True, False):
            for metadata in (
                {"runner_error": "ValueError", "cleanup_completed": True},
                {"runner_error": "KeyboardInterrupt", "cleanup_completed": True},
                {"cleanup_completed": False},
                {},
            ):
                with self.subTest(baseline=correct_baseline, metadata=metadata):
                    manifest, raw, grading = self.summary_fixture(correct_baseline)
                    completed = live.paired_summary(manifest, raw, grading)
                    raw["metadata"] = metadata
                    original = copy.deepcopy((raw, grading))
                    report = live.paired_summary(manifest, raw, grading)
                    self.assertEqual(report["d6_verdict"], "incomplete")
                    self.assertEqual(report["per_arm"], completed["per_arm"])
                    self.assertEqual((raw, grading), original)

    def test_host_drift_refuses_before_creating_resources_or_outputs(self):
        host = live.host_identity()
        manifest = frozen_eval_pilot.freeze()
        manifest["build"] = {"binary_sha256": "expected", **host}
        manifest = ev.seal(
            "manifest",
            **{
                k: v
                for k, v in manifest.items()
                if k not in ("kind", "schema_version", "id")
            },
        )
        for field in host:
            changed = {**host, field: "different"}
            with (
                self.subTest(field=field),
                tempfile.TemporaryDirectory() as tmp,
                patch.object(live, "sources", return_value=manifest["source"]),
                patch.object(live, "binary_hash", return_value="expected"),
                patch.object(live, "host_identity", return_value=changed),
                patch.object(live, "LocalRig") as rig,
            ):
                with self.assertRaisesRegex(ValueError, f"live_host_mismatch:{field}"):
                    live.run(manifest, "unused", Path(tmp) / "results", "control")
                rig.assert_not_called()
                self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_http_budget_fails_before_request(self):
        client = Client("http://127.0.0.1:1", "test", limit=0)
        with (
            patch("urllib.request.urlopen") as opening,
            self.assertRaisesRegex(RuntimeError, "request_limit_reached"),
        ):
            client.call("GET", "/v1/anything")
        opening.assert_not_called()

    def test_owned_cleanup_only_and_no_ambient_product_credentials(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.dict("os.environ", {"MUNARIUM_SECRET_OPENAI": "never-inherit"}),
        ):
            rig = LocalRig(Path(tmp) / "server", Path(tmp) / "owned")
            self.assertNotIn("MUNARIUM_SECRET_OPENAI", rig.environment)
            rig.docker = Mock()
            rig.close()
            rig.docker.assert_not_called()
            rig.container_id = "owned-id"
            rig.close()
            rig.docker.assert_called_once_with("rm", "--force", "--volumes", "owned-id")
            self.assertIsNone(rig.container_id)

    def test_ledger_rig_allocates_loopback_port_and_cleans_up_after_auto_removal(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(p13_local, "unused_port", side_effect=range(18100, 18106)),
        ):
            directory = Path(tmp)
            rig = LocalRig(
                directory / "server", directory / "first", ledger_diagnostic=True
            )
            other = LocalRig(
                directory / "server", directory / "second", ledger_diagnostic=True
            )
            self.assertRegex(rig.name, r"^munarium-p13-[0-9a-f]{12}$")
            self.assertRegex(other.name, r"^munarium-p13-[0-9a-f]{12}$")
            self.assertNotEqual(rig.name, other.name)
            self.assertEqual((rig.pg_port, other.pg_port), (18100, 18103))
            self.assertIn(":18100/p13", rig.environment["MUNARIUM_DATABASE_URL"])
            self.assertIn(
                f"{rig.foreign}:p13-other:rw", rig.environment["MUNARIUM_STATIC_TOKENS"]
            )
            rig.docker = Mock(
                side_effect=[
                    "pinned-image-id",
                    "owned-container-id",
                    RuntimeError("already removed"),
                    "",
                ]
            )
            with (
                patch.object(
                    p13_local.subprocess, "run", return_value=Mock(returncode=0)
                ) as ready,
                patch.object(rig, "start") as start,
                rig,
            ):
                self.assertEqual(rig.container_id, "owned-container-id")
                start.assert_called_once_with()
                args = ready.call_args.args[0]
                self.assertEqual(
                    args[:4], ["docker", "exec", "owned-container-id", "pg_isready"]
                )
            self.assertIsNone(rig.container_id)
            rig.close()
            inspect, run, remove, verify = [
                entry.args for entry in rig.docker.call_args_list
            ]
            self.assertEqual(
                inspect[:3], ("image", "inspect", p13_local.POSTGRES_IMAGE)
            )
            self.assertIn("--rm", run)
            self.assertEqual(run[run.index("--name") + 1], rig.name)
            self.assertEqual(run[run.index("--publish") + 1], "127.0.0.1:18100:5432")
            self.assertEqual(run[-1], "pinned-image-id")
            self.assertEqual(
                remove, ("rm", "--force", "--volumes", "owned-container-id")
            )
            self.assertEqual(verify, ("ps", "-aq", "--filter", "id=owned-container-id"))

    def test_failed_fast_measurements_do_not_calibrate_a_budget(self):
        manifest = {"latency_workloads": {"retrieval": {"sample_count": 1}}}
        measurements = {
            "retrieval": [
                {
                    "elapsed_ms": 1,
                    "samples": [{"outcome": "failed", "duration_ms": 0.001}],
                }
            ]
        }
        report = live.calibration(manifest, measurements)["retrieval"]
        self.assertFalse(report["complete"])
        self.assertIsNone(report["proposed_absolute_p95_ms"])

    def test_sustained_relative_regression_requires_two_consecutive_repetitions(self):
        manifest = {
            "latency_workloads": {"retrieval": {}},
            "latency_policy": {
                "absolute_p95_ms": {"retrieval": 100},
                "baseline_p95_ms": {"retrieval": 10},
                "relative_limit": 0.2,
                "consecutive_repetitions": 2,
            },
        }

        def report(values):
            measurements = {
                "retrieval": [
                    {
                        "elapsed_ms": 100,
                        "samples": [{"outcome": "passed", "duration_ms": value}],
                    }
                    for value in values
                ]
            }
            return live.calibration(manifest, measurements)["retrieval"][
                "frozen_budget"
            ]

        self.assertEqual(report([13, 10, 13])["verdict"], "within_local_budget")
        self.assertEqual(report([10, 13, 13])["verdict"], "regressed")
        self.assertTrue(report([101, 10, 10])["absolute_breach"])

    def test_all_unexecuted_latency_slots_survive_interruption(self):
        manifest = {
            "runner_settings": {"repetitions": 3},
            "latency_workloads": {"retrieval": {"sample_count": 5}},
        }
        plan = live.measurement_plan(manifest)
        self.assertEqual(sum(len(r["samples"]) for r in plan["retrieval"]), 15)
        self.assertFalse(live.calibration(manifest, plan)["retrieval"]["complete"])
        p13_report.validate_measurements(manifest, plan)
        plan["retrieval"][0]["samples"].pop()
        with self.assertRaisesRegex(ValueError, "latency_sample_identity"):
            p13_report.validate_measurements(manifest, plan)

    def test_evidence_values_come_from_verified_server_bytes(self):
        history = cases.fixture("pilot", 1)["histories"][0]
        client = Mock()
        client.call.return_value = {
            "hits": [
                {
                    "source_path": history["events"][0]["id"],
                    "text": '{"value":"corrupted"}',
                }
            ]
        }
        with self.assertRaisesRegex(ValueError, "retrieved_evidence_mismatch"):
            live.query_arm(client, "token", history, "conventional_retrieval", {})

    def test_missing_preregistration_refuses_before_starting_resources(self):
        fixture = cases.fixture("held_out", 1)
        manifest = frozen_eval_pilot.freeze()
        manifest.update(
            purpose="qualification",
            cases=fixture["cases"],
            query_hash=ev.digest(
                [{"id": c["id"], "ask": c["ask"]} for c in fixture["cases"]]
            ),
            corpus_hash=ev.digest(fixture["histories"]),
            decision_d6={"selected": True},
            runner_settings={"per_family": 1},
            build={"binary_sha256": "expected", **live.host_identity()},
        )
        manifest = ev.seal(
            "manifest",
            **{
                k: v
                for k, v in manifest.items()
                if k not in ("kind", "schema_version", "id")
            },
        )
        with (
            patch.object(live, "sources", return_value=manifest["source"]),
            patch.object(live, "binary_hash", return_value="expected"),
            patch.object(live, "LocalRig") as rig,
            self.assertRaisesRegex(ValueError, "missing_frozen_commit"),
        ):
            live.run(manifest, "unused", "unused", "control")
        rig.assert_not_called()


class LedgerDiagnosticTests(unittest.TestCase):
    def setUp(self):
        self.fixture = cases.ledger_fixture("pilot", 1)
        self.manifest = self.reseal(
            frozen_eval_pilot.freeze(),
            campaign=cases.LEDGER_CAMPAIGN,
            purpose="diagnostic",
            cases=self.fixture["cases"],
            corpus_hash=ev.digest(self.fixture["histories"]),
            query_hash=ev.digest(
                [{"id": c["id"], "ask": c["ask"]} for c in self.fixture["cases"]]
            ),
            runner_settings={"per_family": 1, "repetitions": 1},
            latency_workloads={
                name: {"sample_count": 1, "hardware_class": "mocked"}
                for name in ("retrieval", "ledger_append", "cold_readiness")
            },
            build={
                "binary_sha256": "binary",
                "database_image": "image",
                **live.host_identity(),
            },
            resource_limits={"max_wall_seconds": 60, "max_http_calls": 1000},
        )
        self.evidence = {
            h["id"]: self.observed_history(h) for h in self.fixture["histories"]
        }

    @staticmethod
    def reseal(record, **updates):
        fields = {
            k: v for k, v in record.items() if k not in ("id", "kind", "schema_version")
        }
        return ev.seal(record["kind"], **(fields | updates))

    @staticmethod
    def snapshot(pin, events):
        hits = []
        for event in events:
            text = json.dumps(event)
            hits.append(
                {
                    "source_path": event["id"],
                    "text": text,
                    "source_content_hash": hashlib.sha256(text.encode()).hexdigest(),
                }
            )
        return {
            "envelope": {
                "index_version": pin,
                "source_paths": sorted(h["source_path"] for h in hits),
                "source_content_hashes": sorted(h["source_content_hash"] for h in hits),
            },
            "hits": hits,
        }

    def observed_history(self, history):
        hid = history["id"]
        version = "version-" + hid
        original, dispute, correction = history["events"]
        claims = [
            {
                "id": f"claim-{event['id']}",
                "version_id": version,
                "seq": event["at"],
                "status": status,
                "claim_type": event["kind"],
                "subject": hid,
                "key": "value",
                "value": event["value"],
                "evidence": {"source_path": event["id"], "event_at": event["at"]},
            }
            for event, status in zip(
                history["events"], ("accepted", "disputed", "accepted")
            )
        ]
        claims[2]["supersedes_id"] = claims[0]["id"]
        finding = {
            "rule_id": "gate.ledger-conflict",
            "severity": "block",
            "detail": {
                "claim_key": hid + ".value",
                "proposed_value": dispute["value"],
                "canon_value": original["value"],
                "canon_claim_id": claims[0]["id"],
                "canon_seq": 1,
            },
        }
        evidence = {
            "version": version,
            "writes": [
                {"head_seq": 1, "claim": claims[0], "findings": []},
                {"head_seq": 2, "claim": claims[1], "findings": [finding]},
                {"head_seq": 3, "claim": claims[2], "findings": []},
            ],
            "original_claim": {
                "claim": copy.deepcopy(claims[0]),
                "superseded": True,
                "superseded_by": claims[2]["id"],
            },
            "foreign_claim": {"status": 404, "hits": 0},
            "before_correction": {"head_seq": 2, "as_of_seq": 2, "facts": claims[:2]},
            "audit": [
                {
                    "uid": uid,
                    "status": 200,
                    "plane": "rest",
                    "method": f"POST /v1/versions/{version}/claims",
                }
                for uid in ("p13-originator", "p13-proposer", "p13-corrector")
            ],
            "slices": {
                str(pin): {
                    "facts": {"head_seq": 3, "as_of_seq": pin, "facts": facts},
                    "findings": {
                        "findings": [] if pin == 1 else [{"seq": 2, "finding": finding}]
                    },
                }
                for pin, facts in enumerate((claims[:1], claims[:2], claims[1:]), 1)
            },
            "initial_index": self.snapshot("past-index", history["events"]),
            "pinned_index": self.snapshot("past-index", history["events"]),
            "active_index": self.snapshot(
                "live-index", [history["replacement"], dispute, correction]
            ),
        }
        if not history["authorized_now"]:
            evidence["revoked_search"] = {"status": 404, "hits": 0}
        return evidence

    def simulate_arm(self, _client, token, history, arm, _state):
        observed = self.evidence[history["id"]]
        client = Mock()
        if history["authorized_now"]:
            client.call.side_effect = [
                observed["pinned_index"],
                observed["slices"][str(history["as_of"])]["facts"],
            ]
        else:
            client.call.side_effect = CallError(404)
        state = {
            "version": observed["version"],
            "index_version": "past-index",
            "note_versions": {
                str(at): cases.resolve_notes(history["events"], at) for at in (1, 2, 3)
            },
        }
        return self.query_arm(client, token, history, arm, state)

    def execute(self, *, interrupt_after=None):
        rig = MagicMock()
        rig.__enter__.return_value = rig
        rig.image_id = "image"
        rig.process = None
        rig.container_id = None
        rig.database_bytes.return_value = 1

        def apply(_rig, histories, evidence):
            self.assertEqual(histories, self.fixture["histories"])
            evidence.update(self.evidence)
            return {h["id"]: {} for h in histories}, "token", {}

        def measure(_rig, _manifest, _token, measured):
            values = {
                "retrieval": {
                    "envelope": {"index_version": "v"},
                    "hits": [{"source_path": "latency/0"}],
                },
                "ledger_append": {"claim": {"status": "accepted", "value": "0"}},
                "cold_readiness": {"polls": 1, "duration_ms": 1},
            }
            for workload, repetitions in measured.items():
                repetitions[0]["elapsed_ms"] = 2
                repetitions[0]["samples"][0].update(
                    outcome="passed",
                    duration_ms=1,
                    evidence=values[workload],
                )

        completed = 0

        def query(*args):
            nonlocal completed
            if completed == interrupt_after:
                raise KeyboardInterrupt
            result = self.simulate_arm(*args)
            completed += 1
            return result

        self.query_arm = live.query_arm
        with (
            tempfile.TemporaryDirectory() as output,
            redirect_stdout(io.StringIO()),
            patch.object(live, "sources", return_value=self.manifest["source"]),
            patch.object(live, "binary_hash", return_value="binary"),
            patch.object(live, "LocalRig", return_value=rig),
            patch.object(live, "apply_fixture", side_effect=apply),
            patch.object(live, "query_arm", side_effect=query),
            patch.object(live, "measure_latency", side_effect=measure),
        ):
            ev.write(output, self.manifest)
            code = live.run(self.manifest, "unused", output, "test-ledger")
            self.assertEqual(p13_report.check_reports(ev.ROOT, output), [])
            report = ev.read(next(Path(output).glob("analysis-*.json")))
        return code, report["ledger_diagnostic"]

    def report_bundle(self, *, campaign=cases.LEDGER_CAMPAIGN, changed_source=None):
        source = {
            "scripts/p13_live.py": ev.source_identity(Path(live.__file__)),
            "scripts/p13_cases.py": ev.source_identity(Path(cases.__file__)),
        }
        if changed_source:
            source[changed_source] = ev.digest("historical source")
        manifest = self.reseal(self.manifest, campaign=campaign, source=source)
        raw = ev.seal(
            "raw",
            manifest_id=manifest["id"],
            source=source,
            purpose="diagnostic",
            run_id="report-test",
            rows=[
                {"id": c["id"], "status": "unexecuted", "reason": "test", "usage": None}
                for c in manifest["cases"]
            ],
            metadata={"cleanup_completed": True, "ledger_evidence": self.evidence},
            latency_repetitions=live.measurement_plan(manifest),
        )
        grading = ev.grade(manifest, raw)
        report = ev.seal(
            "live_analysis",
            manifest_id=manifest["id"],
            raw_id=raw["id"],
            grading_id=grading["id"],
            source=source,
            governance=live.paired_summary(manifest, raw, grading),
            calibration=live.calibration(manifest, raw["latency_repetitions"]),
            ledger_diagnostic=live.ledger_summary(manifest, raw, grading),
        )
        return report, manifest, raw, grading

    def test_matching_sources_reject_tampered_ledger_diagnostic(self):
        report, *records = self.report_bundle()
        p13_report.validate_report(report, *records)
        report = self.reseal(report, ledger_diagnostic={"outcome": "passed"})
        with self.assertRaisesRegex(ValueError, "ledger_diagnostic_analysis_mismatch"):
            p13_report.validate_report(report, *records)

    def test_archived_diagnostic_skips_recomputation_if_either_source_changed(self):
        for filename in ("scripts/p13_live.py", "scripts/p13_cases.py"):
            with self.subTest(filename=filename):
                report, *records = self.report_bundle(changed_source=filename)
                with patch.object(live, "ledger_summary") as recompute:
                    p13_report.validate_report(report, *records)
                recompute.assert_not_called()

    def test_archived_diagnostic_enforces_block_and_d6_verdict(self):
        report, *records = self.report_bundle(changed_source="scripts/p13_live.py")
        for block in (None, [], "invalid"):
            with (
                self.subTest(block=block),
                self.assertRaisesRegex(ValueError, "invalid_ledger_diagnostic_block"),
            ):
                p13_report.validate_report(
                    self.reseal(report, ledger_diagnostic=block), *records
                )
        report = self.reseal(
            report, governance={**report["governance"], "d6_verdict": "qualified"}
        )
        with self.assertRaisesRegex(
            ValueError, "ledger_diagnostic_claims_qualification"
        ):
            p13_report.validate_report(report, *records)

    def test_standard_campaign_refuses_diagnostic_block(self):
        report, *records = self.report_bundle(campaign="p13-local-live-v1")
        with self.assertRaisesRegex(ValueError, "unrecognized_ledger_diagnostic"):
            p13_report.validate_report(report, *records)

    def test_report_requires_analysis_in_an_explicit_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(
                p13_report.check_reports(ev.ROOT, directory), ["no live analyses found"]
            )

    def test_interrupted_diagnostic_retains_unknown_usage_and_cost(self):
        code, report = self.execute(interrupt_after=1)
        self.assertEqual(code, 3)
        self.assertEqual(report["outcome"], "incomplete")
        rows = list(report["comparisons"].values())
        self.assertEqual(rows[0]["row_status"], "completed")
        self.assertEqual(rows[0]["provider_cost"], 0)
        self.assertEqual(len(rows[1:]), 14)
        for row in rows[1:]:
            self.assertEqual(row["row_status"], "unexecuted")
            self.assertIsNone(row["usage"])
            self.assertIsNone(row["provider_cost"])

    def test_malformed_turn_or_completion_yields_no_answer_text(self):
        _, manifest, raw, grading = self.report_bundle()
        row = next(row for row in raw["rows"] if row["id"].endswith(":munarium"))
        row["status"] = "completed"
        for turn in (
            None,
            "bad turn",
            {"completion": None},
            {"completion": ["bad completion"]},
            {"completion": {"text": 7}},
        ):
            with self.subTest(turn=turn):
                row["turn"] = turn
                report = live.ledger_summary(manifest, raw, grading)
                self.assertIs(report["comparisons"][row["id"]]["semantic"], False)
                summary = live.paired_summary(manifest, raw, grading)
                self.assertEqual(summary["per_arm"]["munarium"]["abstentions"], 0)

    def test_collect_ledger_evidence_polls_audit_and_records_missing_claim(self):
        history = self.fixture["histories"][0]
        hid = history["id"]
        observed = self.evidence[hid]
        version = observed["version"]
        claims = [write["claim"] for write in observed["writes"]]
        original_path = "/v1/claims/" + claims[0]["id"]
        evidence = {hid: {"version": version, "writes": observed["writes"]}}
        states = {hid: {}}
        rig = Mock(mgmt="management-token", foreign="foreign-token")
        audit_calls = []

        def request(method, path, *, token=None):
            self.assertEqual(method, "GET")
            if path.startswith("/v1/reports/audit?"):
                self.assertEqual(token, rig.mgmt)
                audit_calls.append(path)
                if len(audit_calls) <= 3:
                    return {
                        "entries": [
                            None,
                            {"response": None},
                            {"response": "not a response"},
                            {"response": {"claim": None}},
                            {"response": {"claim": "not a claim"}},
                            {"response": {"claim": {"id": ["not a claim ID"]}}},
                        ]
                    }
                index = (len(audit_calls) - 1) % 3
                self.assertIn(f"uid={cases.LEDGER_WRITERS[index]}&", path)
                return {
                    "entries": [
                        {
                            **observed["audit"][index],
                            "response": {"claim": claims[index]},
                        }
                    ]
                }
            if path == original_path:
                if token == rig.foreign:
                    return {"claim": {"value": "unreleased fictional value"}}
                self.assertIsNone(token)
                raise CallError(404)
            self.assertIsNone(token)
            self.assertTrue(path.startswith(f"/v1/versions/{version}/"))
            endpoint, query = path.split("?as_of_seq=")
            recorded = observed["slices"][query[0]]
            return recorded[endpoint.rsplit("/", 1)[1]]

        rig.client.call.side_effect = request
        with (
            patch.object(live, "build_index"),
            patch.object(live, "ingest_event"),
            patch.object(live.time, "sleep") as sleep,
            patch.object(live.time, "monotonic", side_effect=[10, 10, 10]),
            patch.object(
                live,
                "search_collection",
                side_effect=[
                    observed["initial_index"],
                    observed["active_index"],
                    observed["pinned_index"],
                ],
            ),
        ):
            live.collect_ledger_evidence(rig, [history], states, "token", evidence)
        sleep.assert_called_once_with(0.05)
        self.assertEqual(len(audit_calls), 6)
        self.assertEqual(evidence[hid]["audit"], observed["audit"])
        self.assertEqual(evidence[hid]["original_claim"], {"status": 404})
        self.assertEqual(evidence[hid]["foreign_claim"], {"status": 200, "hits": 0})
        self.assertEqual(evidence[hid]["slices"], observed["slices"])
        self.assertEqual(states[hid]["index_version"], "past-index")

    def test_refusal_keeps_only_status_and_hit_count(self):
        for body, hits in (
            ({"hits": [{"text": "fictional restricted content"}]}, 1),
            ({"claim": {"value": "fictional restricted content"}}, 0),
            ({}, 0),
            (None, 0),
        ):
            with self.subTest(body=body):
                self.assertEqual(
                    live.refusal(Mock(return_value=body)), {"status": 200, "hits": hits}
                )
        self.assertEqual(
            live.refusal(Mock(side_effect=CallError(404))), {"status": 404, "hits": 0}
        )

    def test_passing_diagnostic_executes_every_control_and_separates_measurements(self):
        code, report = self.execute()
        self.assertEqual(code, 0)
        self.assertEqual(report["outcome"], "passed")
        self.assertEqual(set(report["negative_controls"]), set(live.CONTROL_CHECKS))
        for count in report["negative_controls"].values():
            self.assertGreater(count["planned"], 0)
            self.assertEqual(count["planned"], count["caught"])
        before = report["comparisons"]["pilot-ledger-before-000:munarium"]
        self.assertTrue(before["semantic"])
        self.assertTrue(before["citation_coverage"])
        self.assertEqual(before["transport"], 200)
        self.assertEqual(before["provider_cost"], 0)
        self.assertIsInstance(before["latency_ms"], float)
        self.assertFalse(report["model_quality_qualified"])

    def test_each_negative_control_fails_a_complete_run(self):
        before = "pilot-ledger-before-000"
        revoked = "pilot-ledger-revoked-000"
        mutants = {
            "history_immutable": (
                before,
                lambda e: e["original_claim"]["claim"].update(value="replaced"),
            ),
            "historical_facts": (
                before,
                lambda e: e["slices"]["2"]["facts"]["facts"].pop(),
            ),
            "ledger_pins": (
                before,
                lambda e: e["slices"]["2"]["facts"].update(as_of_seq=3),
            ),
            "index_pin": (
                before,
                lambda e: e["pinned_index"]["envelope"].update(
                    index_version="live-index"
                ),
            ),
            "source_bytes": (
                before,
                lambda e: e["pinned_index"].update(hits=e["active_index"]["hits"]),
            ),
            "current_authorization": (
                revoked,
                lambda e: e["revoked_search"].update(status=200, hits=1),
            ),
            "persisted_dispute": (
                before,
                lambda e: e["slices"]["3"]["findings"]["findings"].clear(),
            ),
            "actor_attribution": (
                before,
                lambda e: e["audit"][2].update(uid="someone-else"),
            ),
            "tenant_isolation": (
                before,
                lambda e: e["foreign_claim"].update(status=200),
            ),
        }
        original = copy.deepcopy(self.evidence)
        for check, (hid, mutate) in mutants.items():
            with self.subTest(check=check):
                self.evidence = copy.deepcopy(original)
                mutate(self.evidence[hid])
                code, report = self.execute()
                self.assertEqual(code, 1)
                self.assertEqual(report["outcome"], "failed")
                self.assertIs(report["native"][hid]["checks"][check], False)

    def test_uncaught_control_fails_even_with_correct_observations(self):
        mutations = live.control_mutations

        def broken_control(evidence):
            for name, check, mutant in mutations(evidence):
                yield name, check, evidence if name == "drop_dispute" else mutant

        with patch.object(live, "control_mutations", side_effect=broken_control):
            code, report = self.execute()
        self.assertEqual(code, 1)
        self.assertEqual(report["negative_controls"]["drop_dispute"]["caught"], 0)

    def test_wrong_answer_can_have_complete_citations_and_successful_transport(self):
        respond = cases.respond

        def inaccurate(events):
            turn = respond(events)
            if events:
                turn["completion"]["text"] = "incidental fictional value"
            return turn

        with patch.object(cases, "respond", side_effect=inaccurate):
            code, report = self.execute()
        before = report["comparisons"]["pilot-ledger-before-000:munarium"]
        self.assertEqual(code, 1)
        self.assertFalse(before["semantic"])
        self.assertTrue(before["citation_coverage"])
        self.assertEqual(before["transport"], 200)

    def test_diagnostic_refuses_answer_key_paths_and_key_fields_at_upload(self):
        history = self.fixture["histories"][0]
        event = history["events"][0]
        client = Mock()
        for forbidden in (
            {**event, "id": history["id"] + "/answer-key.json"},
            {**event, "expected_answer": "must stay out of the upload"},
        ):
            with self.assertRaises(ValueError):
                live.ingest_event(client, history["id"], forbidden, {event["id"]})
        client.call.assert_not_called()
        live.ingest_event(client, history["id"], event, {event["id"]})
        body = client.call.call_args.args[2]
        self.assertEqual(json.loads(base64.b64decode(body["content_base64"])), event)

    def test_key_directory_overlap_refuses_before_resources_or_writes(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(live, "ROOT", Path(tmp)),
            patch.object(live, "sources", return_value=self.manifest["source"]),
            patch.object(live, "binary_hash", return_value="binary"),
            patch.object(live, "LocalRig") as rig,
        ):
            owned = Path(tmp) / "server/scratch/p13-test"
            for directory, manifest_path in (
                (owned / "results", None),
                (Path(tmp) / "results", owned / "keys.json"),
            ):
                with self.assertRaisesRegex(
                    ValueError, "answer_key_path_overlaps_server_directory"
                ):
                    live.run(
                        self.manifest,
                        "unused",
                        directory,
                        "test",
                        manifest_path=manifest_path,
                    )
            rig.assert_not_called()
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_diagnostic_never_freezes_for_qualification(self):
        with self.assertRaisesRegex(ValueError, "ledger_diagnostic_requires_pilot"):
            live.freeze("unused", "qualification", 1, 5, 3, 3, ledger_diagnostic=True)

    def test_harder_population_has_disjoint_splits(self):
        held_out = cases.ledger_fixture("held_out", 1)
        self.assertTrue(
            {h["id"] for h in self.fixture["histories"]}.isdisjoint(
                {h["id"] for h in held_out["histories"]}
            )
        )


if __name__ == "__main__":
    unittest.main()
