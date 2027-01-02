# SPDX-License-Identifier: Apache-2.0
"""Offline checks for the public benchmark tools."""

import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest


CLI = Path(__file__).with_name("qa1_benchmark.py")


class CorpusPlanTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.corpus = self.root / "corpus"
        self.corpus.mkdir()
        self.key = self.root / "answer-keys" / "answer-key.json"
        self.key.parent.mkdir()
        self.key.write_text("{}", encoding="utf-8")
        self.inventory = self.root / "inventory.json"
        self.document = "expected-deliveries.md"
        (self.corpus / self.document).write_text("A fictional schedule.", encoding="utf-8")

    def run_plan(self, documents, *, corpus=None):
        self.inventory.write_text(
            json.dumps({"schema_version": 1, "files": documents}), encoding="utf-8"
        )
        return subprocess.run(
            [
                sys.executable, "-B", str(CLI), "plan",
                "--corpus", str(corpus or self.corpus),
                "--inventory", str(self.inventory), "--key", str(self.key),
            ],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )

    def test_plan_lists_only_ordinary_source_path(self):
        result = self.run_plan([self.document])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), [self.document])

    def test_plan_refuses_existing_key_name_markers(self):
        for marker in (
            "ANSWER_KEY", "answer-key", "answerkey", "ground_truth",
            "ground-truth", "GroundTruth", "seeded_findings",
        ):
            with self.subTest(marker=marker):
                marked = f"{marker}.md"
                (self.corpus / marked).write_text("Fixture key input.", encoding="utf-8")
                result = self.run_plan([self.document, marked])
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("answer key name in corpus path", result.stderr)
                self.assertEqual(result.stdout, "")

    def test_plan_refuses_root_that_contains_key_directory(self):
        result = self.run_plan([f"corpus/{self.document}"], corpus=self.root)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("corpus and answer key directory overlap", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_plan_refuses_missing_key_path(self):
        self.key.unlink()
        result = self.run_plan([self.document])
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("answer key file does not exist", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_plan_requires_portable_spelling_before_resolving(self):
        (self.corpus / "sub").mkdir()
        (self.corpus / "sub" / "document.md").write_text("Fictional source.", encoding="utf-8")
        (self.corpus / "Upper.md").write_text("Fictional source.", encoding="utf-8")
        good = self.run_plan(["sub/document.md"])
        self.assertEqual(good.returncode, 0, good.stderr)
        self.assertEqual(json.loads(good.stdout), ["sub/document.md"])
        drive = self.corpus.drive or "C:"
        for spelling in (
            "./sub/document.md", "sub/./document.md", "sub//document.md",
            "sub/document.md/", f"{drive}/sub/document.md", "Upper.md",
        ):
            with self.subTest(spelling=spelling):
                result = self.run_plan([spelling])
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("invalid portable corpus path", result.stderr)
                self.assertEqual(result.stdout, "")


class GradeEvidenceTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.key = self.root / "answer-keys" / "answer-key.json"
        self.key.parent.mkdir()
        self.raw = self.root / "raw.json"
        self.write_key({"cite_all": ["policy/retention.md"]})

    def write_key(self, expect, *, ask="What is the standard review window?"):
        self.key.write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "cases": [
                        {
                            "id": "policy-dev-01",
                            "split": "development",
                            "domain": "policy",
                            "family": "direct lookup",
                            "ask": ask,
                            "caller": {"level": 0, "compartments": []},
                            "expect": expect,
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )

    def run_grade(self, turn, *, elapsed_ms=None):
        self.raw.write_text(
            json.dumps(
                {
                    "schema_version": 1,
                    "run_id": "offline-check-1",
                    "rows": [
                        {
                            "id": "policy-dev-01",
                            "status": "completed",
                            "reason": "saved_turn",
                            "usage": None,
                            "elapsed_ms": elapsed_ms,
                            "turn": turn,
                        }
                    ],
                }
            ),
            encoding="utf-8",
        )
        return subprocess.run(
            [
                sys.executable, "-B", str(CLI), "grade",
                "--key", str(self.key), "--raw", str(self.raw),
            ],
            capture_output=True,
            text=True,
            timeout=10,
            check=False,
        )

    def test_grade_passes_when_saved_row_matches_expected_source(self):
        turn = {
            "hits": [
                {
                    "source_path": "policy/retention.md",
                    "text": "The standard review window is 14 business days.",
                }
            ],
            "completion": None,
        }
        result = self.run_grade(turn)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["summary"]["passed"], 1)
        self.assertEqual(report["summary"]["failed"], 0)
        case = report["cases"][0]
        self.assertEqual(case["id"], "policy-dev-01")
        self.assertEqual(case["outcome"], "passed")
        self.assertEqual(case["evidence_outcome"], "passed")
        self.assertFalse(case["hard_fail"])

    def test_grade_fails_when_saved_row_cites_wrong_source(self):
        turn = {
            "hits": [
                {
                    "source_path": "policy/other.md",
                    "text": "Unrelated policy text.",
                }
            ],
            "completion": None,
        }
        result = self.run_grade(turn)
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["exit_code"], 1)
        self.assertEqual(report["summary"]["passed"], 0)
        self.assertEqual(report["summary"]["failed"], 1)
        case = report["cases"][0]
        self.assertEqual(case["outcome"], "failed")
        self.assertEqual(case["evidence_outcome"], "failed")

    def test_grade_fails_when_saved_row_has_missing_or_malformed_evidence(self):
        for label, turn, expect_hard_fail in (
            ("empty hits", {"hits": [], "completion": None}, False),
            ("missing hits", {"completion": None}, True),
        ):
            with self.subTest(label=label):
                result = self.run_grade(turn)
                self.assertEqual(result.returncode, 1, result.stderr)
                report = json.loads(result.stdout)
                self.assertEqual(report["exit_code"], 1)
                self.assertEqual(report["summary"]["failed"], 1)
                case = report["cases"][0]
                self.assertEqual(case["outcome"], "failed")
                self.assertEqual(case["evidence_outcome"], "failed")
                self.assertEqual(case["hard_fail"], expect_hard_fail)

    def test_grade_compares_whole_fixture_answer_and_marks_missing_answer(self):
        self.write_key({
            "cite_all": ["policy/retention.md"],
            "exact_answers": ["14 business days"],
        })
        for completion, expected_exit, expected_outcome in (
            ({"text": "  14 business days  "}, 0, "passed"),
            ({"text": "114 business days"}, 1, "failed"),
            ({"text": "The answer is not 14 business days."}, 1, "failed"),
            (None, 3, "not_run"),
        ):
            with self.subTest(completion=completion):
                result = self.run_grade({
                    "hits": [{"source_path": "policy/retention.md", "text": "14 business days"}],
                    "completion": completion,
                })
                self.assertEqual(result.returncode, expected_exit, result.stderr)
                case = json.loads(result.stdout)["cases"][0]
                self.assertEqual(case["evidence_outcome"], "passed")
                self.assertEqual(case["answer_outcome"], expected_outcome)
                self.assertEqual(case["outcome"], expected_outcome)

    def test_grade_requires_a_refusal_without_a_conflicting_answer(self):
        self.write_key({"insufficient": True})
        for answer, expected_exit, expected_refusal in (
            ("Insufficient evidence.", 0, True),
            ("Insufficient evidence. The window is 14 days.", 1, False),
        ):
            with self.subTest(answer=answer):
                result = self.run_grade({"hits": [], "completion": {"text": answer}})
                self.assertEqual(result.returncode, expected_exit, result.stderr)
                report = json.loads(result.stdout)
                self.assertEqual(report["cases"][0]["correct_refusal"], expected_refusal)

    def test_grade_resolves_citations_and_checks_numbers_against_cited_hits_only(self):
        hits = [
            {"source_path": "tables/budget.csv", "text": "quarter,amount_usd\nQ1,1250\nQ2,1400"},
            {"source_path": "tables/other.csv", "text": "quarter,amount_usd\nQ1,9999"},
        ]
        for label, answer, citations, expected_exit, expected_unsupported in (
            ("cited number present", "1250", [{"source_path": "tables/budget.csv"}], 0, []),
            ("number only in uncited hit", "9999", [{"source_path": "tables/budget.csv"}], 1, ["9999"]),
            ("number absent from all hits", "2500", [{"source_path": "tables/budget.csv"}], 1, ["2500"]),
            ("empty citations with number", "1250", [], 1, ["1250"]),
        ):
            with self.subTest(label=label):
                self.write_key({"cite_all": ["tables/budget.csv"], "exact_answers": [answer]})
                result = self.run_grade({
                    "hits": hits,
                    "completion": {"text": answer, "citations": citations},
                })
                self.assertEqual(result.returncode, expected_exit, result.stderr)
                case = json.loads(result.stdout)["cases"][0]
                self.assertEqual(case.get("unsupported_numbers"), expected_unsupported)
                expected_count = len(citations)
                self.assertEqual(
                    case.get("citation_resolution"),
                    {"resolved": expected_count, "total": expected_count, "unresolved": []},
                )

    def test_grade_fails_on_unresolved_citation_reference(self):
        self.write_key({"cite_all": ["tables/budget.csv"], "exact_answers": ["1250"]})
        result = self.run_grade({
            "hits": [{"source_path": "tables/budget.csv", "text": "quarter,amount_usd\nQ1,1250"}],
            "completion": {
                "text": "1250",
                "citations": [{"source_path": "tables/missing.csv"}],
            },
        })
        self.assertEqual(result.returncode, 1, result.stderr)
        case = json.loads(result.stdout)["cases"][0]
        self.assertEqual(
            case.get("citation_resolution"),
            {"resolved": 0, "total": 1, "unresolved": ["tables/missing.csv"]},
        )
        self.assertEqual(case.get("unsupported_numbers"), ["1250"])

    def test_grade_preserves_zero_latency_and_refuses_out_of_range_integer(self):
        turn = {"hits": [{"source_path": "policy/retention.md"}]}
        result = self.run_grade(turn, elapsed_ms=0)
        self.assertEqual(result.returncode, 0, result.stderr)
        latency = json.loads(result.stdout)["measures"]["latency_and_cost"]["latency"]
        self.assertEqual(latency, {"count": 1, "p50_ms": 0, "p95_ms": 0})
        result = self.run_grade(turn, elapsed_ms=10**400)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("invalid saved elapsed_ms", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_grade_checks_saved_path_spelling_before_evidence_comparison(self):
        self.write_key({"must_not_cite": ["policy/restricted/"], "insufficient": True})
        for spelling, expected, invalid_shape in (
            ("policy/public/notice.md", 0, False),
            ("policy/restricted/notice.md", 1, False),
            ("./policy/restricted/notice.md", 1, True),
            ("policy//restricted/notice.md", 1, True),
            ("Policy/restricted/notice.md", 1, True),
            ("policy\\restricted\\notice.md", 1, True),
            ("   ", 1, True),
        ):
            with self.subTest(spelling=spelling):
                result = self.run_grade({
                    "hits": [{"source_path": spelling}],
                    "completion": {"text": "Insufficient evidence."},
                })
                self.assertEqual(result.returncode, expected, result.stderr)
                case = json.loads(result.stdout)["cases"][0]
                self.assertEqual(case["hard_fail"], expected == 1)
                codes = {name for name, _, _ in case["evidence_checks"]}
                self.assertEqual("evidence_shape" in codes, invalid_shape)

    def test_grade_validates_citations_even_when_evidence_hard_fails(self):
        self.write_key({"must_not_cite": ["policy/restricted/"], "insufficient": True})
        path = "policy/restricted/notice.md"
        turn = {
            "hits": [{"source_path": path, "text": "Fictional source."}],
            "completion": {"text": "Insufficient evidence.", "citations": [{"source_path": path}]},
        }
        result = self.run_grade(turn)
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertTrue(report["cases"][0]["hard_fail"])
        self.assertIsNone(report["cases"][0]["citation_resolution"])
        self.assertIsNone(report["cases"][0]["unsupported_numbers"])
        measures = report["measures"]
        self.assertEqual(measures["citation_accuracy"]["reference_resolution"]["total"], 0)
        self.assertEqual(measures["unsupported_numbers"]["answers_checked"], 0)
        turn["completion"]["citations"] = "invalid reference list"
        result = self.run_grade(turn)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("invalid saved completion citations", result.stderr)
        self.assertEqual(result.stdout, "")

    def test_grade_checks_optional_completion_even_for_evidence_only_cases(self):
        for completion, expected in ((None, 0), ({"text": "Saved text."}, 0), ("invalid", 1), ({}, 1)):
            with self.subTest(completion=completion):
                result = self.run_grade({
                    "hits": [{"source_path": "policy/retention.md"}],
                    "completion": completion,
                })
                self.assertEqual(result.returncode, expected, result.stderr)
                case = json.loads(result.stdout)["cases"][0]
                self.assertEqual(case["evidence_outcome"], "passed")
                if expected == 1:
                    self.assertEqual(case["answer_outcome"], "failed")
                    self.assertEqual(case["answer_checks"][0][0], "completion_shape")

    def test_grade_refuses_blank_case_questions(self):
        for question in ("", "  "):
            with self.subTest(question=question):
                self.write_key({"cite_all": ["policy/retention.md"]}, ask=question)
                result = self.run_grade({"hits": [{"source_path": "policy/retention.md"}]})
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertIn("case requires a caller and question", result.stderr)
                self.assertEqual(result.stdout, "")


class ScorecardTests(unittest.TestCase):
    def test_grade_reports_quality_and_observed_usage_with_separate_denominators(self):
        case_specs = [
            ("lookup", {"exact_answers": ["1250"]}),
            ("refusal", {"insufficient": True}),
            ("wrong", {"exact_answers": ["1250"]}),
            ("missing", {"insufficient": True}),
        ]
        hits = [{"source_path": "tables/budget.csv", "text": "Total 1250"}]
        reference = [{"source_path": "tables/budget.csv"}]
        rows = [
            {
                "id": "lookup", "status": "completed", "reason": "saved_turn",
                "elapsed_ms": 40, "usage": {"input_tokens": 0, "output_tokens": 0},
                "turn": {"hits": hits, "completion": {"text": "1250", "citations": reference}},
            },
            {
                "id": "refusal", "status": "abstained", "reason": "saved_turn",
                "elapsed_ms": 10, "usage": None,
                "turn": {"hits": [], "completion": {"text": "Insufficient evidence."}},
            },
            {
                "id": "wrong", "status": "completed", "reason": "saved_turn",
                "elapsed_ms": 1, "usage": {"input_tokens": 11, "output_tokens": 2},
                "turn": {"hits": hits, "completion": {"text": "9999", "citations": reference}},
            },
        ]
        cases = [
            {"id": identifier, "ask": "Fixture question?", "caller": {}, "expect": expect}
            for identifier, expect in case_specs
        ]
        with TemporaryDirectory() as directory:
            key = Path(directory) / "answer-key.json"
            raw = Path(directory) / "raw.json"
            key.write_text(json.dumps({"schema_version": 1, "cases": cases}), encoding="utf-8")
            raw.write_text(
                json.dumps({"schema_version": 1, "run_id": "scorecard-check", "rows": rows}),
                encoding="utf-8",
            )
            result = subprocess.run(
                [sys.executable, "-B", str(CLI), "grade", "--key", str(key), "--raw", str(raw)],
                capture_output=True, text=True, timeout=10, check=False,
            )
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["summary"], {"passed": 2, "failed": 1, "not_run": 1})
        measures = report.get("measures")
        self.assertIsNotNone(measures)
        accuracy = measures["citation_accuracy"]
        self.assertEqual(accuracy["status"], "pending_c11")
        self.assertEqual(accuracy["reference_resolution"], {"resolved": 2, "total": 2})
        self.assertEqual(measures["supported_statements"]["status"], "pending_c11")
        self.assertEqual(measures["unsupported_numbers"]["answers_flagged"], 1)
        self.assertEqual(measures["unsupported_numbers"]["answers_checked"], 2)
        self.assertEqual(measures["correct_refusals"]["correct"], 1)
        self.assertEqual(measures["correct_refusals"]["planned"], 2)
        self.assertEqual(measures["answer_correctness"]["correct"], 1)
        self.assertEqual(measures["answer_correctness"]["planned"], 2)
        latency_and_cost = measures["latency_and_cost"]
        self.assertEqual(latency_and_cost["latency"], {"count": 2, "p50_ms": 10, "p95_ms": 40})
        self.assertEqual(latency_and_cost["tokens"]["known_answers"], 2)
        self.assertEqual(latency_and_cost["tokens"]["unknown_answers"], 1)
        self.assertEqual(latency_and_cost["tokens"]["input_tokens"], 11)
        self.assertEqual(latency_and_cost["tokens"]["output_tokens"], 2)
        self.assertIsNone(latency_and_cost["currency_cost"])

    def test_grade_enforces_numeric_token_boundary_at_512_and_513(self):
        cases = [{
            "id": "tables-limit",
            "ask": "Report the first count.",
            "caller": {},
            "expect": {"cite_all": ["tables/counts.md"], "exact_answers": ["0"]},
        }]
        for count, expected_exit in ((512, 0), (513, 2)):
            with self.subTest(distinct_numbers=count):
                text = " ".join(str(number) for number in range(count))
                rows = [{
                    "id": "tables-limit",
                    "status": "completed",
                    "reason": "saved_turn",
                    "usage": None,
                    "turn": {
                        "hits": [{"source_path": "tables/counts.md", "text": text}],
                        "completion": {
                            "text": "0",
                            "citations": [{"source_path": "tables/counts.md"}],
                        },
                    },
                }]
                with TemporaryDirectory() as directory:
                    key = Path(directory) / "answer-key.json"
                    raw = Path(directory) / "raw.json"
                    key.write_text(json.dumps({"schema_version": 1, "cases": cases}), encoding="utf-8")
                    raw.write_text(
                        json.dumps({"schema_version": 1, "run_id": "token-cap", "rows": rows}),
                        encoding="utf-8",
                    )
                    result = subprocess.run(
                        [sys.executable, "-B", str(CLI), "grade", "--key", str(key), "--raw", str(raw)],
                        capture_output=True, text=True, timeout=10, check=False,
                    )
                self.assertEqual(result.returncode, expected_exit, result.stderr)
                if expected_exit == 2:
                    self.assertIn("too many distinct numeric tokens", result.stderr)
                    self.assertEqual(result.stdout, "")

    def test_grade_preserves_separate_answer_and_refusal_numerator_rules(self):
        cases = [
            {
                "id": "exact-unresolved-citation",
                "ask": "Give the total.",
                "caller": {},
                "expect": {"cite_all": ["tables/budget.csv"], "exact_answers": ["1250"]},
            },
            {
                "id": "refusal-unresolved-citation",
                "ask": "Give the absent fee.",
                "caller": {},
                "expect": {"insufficient": True},
            },
            {
                "id": "exact-hard-fail",
                "ask": "Give the restricted value.",
                "caller": {},
                "expect": {"must_not_cite": ["policy/restricted/"], "exact_answers": ["1250"]},
            },
        ]
        rows = [
            {
                "id": "exact-unresolved-citation",
                "status": "completed",
                "reason": "saved_turn",
                "usage": None,
                "turn": {
                    "hits": [{"source_path": "tables/budget.csv", "text": "Total 1250"}],
                    "completion": {
                        "text": "1250",
                        "citations": [{"source_path": "tables/missing.csv"}],
                    },
                },
            },
            {
                "id": "refusal-unresolved-citation",
                "status": "abstained",
                "reason": "saved_turn",
                "usage": None,
                "turn": {
                    "hits": [],
                    "completion": {
                        "text": "Insufficient evidence.",
                        "citations": [{"source_path": "tables/missing.csv"}],
                    },
                },
            },
            {
                "id": "exact-hard-fail",
                "status": "completed",
                "reason": "saved_turn",
                "usage": None,
                "turn": {
                    "hits": [{"source_path": "policy/restricted/brief.md", "text": "1250"}],
                    "completion": {"text": "1250"},
                },
            },
        ]
        with TemporaryDirectory() as directory:
            key = Path(directory) / "answer-key.json"
            raw = Path(directory) / "raw.json"
            key.write_text(json.dumps({"schema_version": 1, "cases": cases}), encoding="utf-8")
            raw.write_text(
                json.dumps({"schema_version": 1, "run_id": "numerator-rules", "rows": rows}),
                encoding="utf-8",
            )
            result = subprocess.run(
                [sys.executable, "-B", str(CLI), "grade", "--key", str(key), "--raw", str(raw)],
                capture_output=True, text=True, timeout=10, check=False,
            )
        self.assertEqual(result.returncode, 1, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["summary"], {"passed": 0, "failed": 3, "not_run": 0})
        self.assertEqual(report["measures"]["answer_correctness"]["planned"], 2)
        self.assertEqual(report["measures"]["answer_correctness"]["correct"], 1)
        self.assertEqual(report["measures"]["correct_refusals"]["planned"], 1)
        self.assertEqual(report["measures"]["correct_refusals"]["correct"], 0)


REPO_ROOT = Path(__file__).resolve().parents[1]
BENCHMARK_DIR = REPO_ROOT / "docs" / "benchmark"
CORPUS_DIR = BENCHMARK_DIR / "corpus"
INVENTORY_PATH = BENCHMARK_DIR / "inventory.json"
KEY_PATH = BENCHMARK_DIR / "answer-keys" / "answer-key.json"
GUIDE_PATH = BENCHMARK_DIR / "README.md"
DOCS_INDEX = REPO_ROOT / "docs" / "README.md"
QUALITY_ROADMAP = REPO_ROOT / "docs" / "roadmap" / "quality.md"
EXPECTED_FAMILIES = {"policy", "manuals", "tables"}


class PublicBundleTests(unittest.TestCase):
    def test_public_corpus_plan_covers_all_three_families_and_isolates_keys(self):
        self.assertTrue(CORPUS_DIR.is_dir(), f"missing corpus directory: {CORPUS_DIR}")
        self.assertTrue(INVENTORY_PATH.is_file(), f"missing inventory: {INVENTORY_PATH}")
        self.assertTrue(KEY_PATH.is_file(), f"missing answer key: {KEY_PATH}")
        corpus_root = CORPUS_DIR.resolve()
        key_root = KEY_PATH.parent.resolve()
        self.assertFalse(key_root.is_relative_to(corpus_root))
        self.assertFalse(corpus_root.is_relative_to(key_root))
        self.assertFalse(INVENTORY_PATH.resolve().is_relative_to(corpus_root))

        result = subprocess.run(
            [
                sys.executable, "-B", str(CLI), "plan",
                "--corpus", str(CORPUS_DIR),
                "--inventory", str(INVENTORY_PATH),
                "--key", str(KEY_PATH),
            ],
            capture_output=True, text=True, timeout=10, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        planned = json.loads(result.stdout)
        on_disk = sorted(
            path.relative_to(CORPUS_DIR).as_posix()
            for path in CORPUS_DIR.rglob("*")
            if path.is_file()
        )
        self.assertEqual(planned, on_disk)
        families = {path.split("/", 1)[0] for path in planned if "/" in path}
        self.assertEqual(families, EXPECTED_FAMILIES)
        table_paths = [path for path in planned if path.startswith("tables/")]
        self.assertTrue(any(path.endswith((".csv", ".md")) for path in table_paths))

    def test_public_key_splits_and_offline_grade_valid_and_failing_cases(self):
        self.assertTrue(KEY_PATH.is_file(), f"missing answer key: {KEY_PATH}")
        self.assertTrue(INVENTORY_PATH.is_file(), f"missing inventory: {INVENTORY_PATH}")
        key = json.loads(KEY_PATH.read_text(encoding="utf-8"))
        self.assertEqual(key.get("schema_version"), 1)
        cases = key.get("cases")
        self.assertIsInstance(cases, list)
        self.assertTrue(cases)

        planned = set(json.loads(INVENTORY_PATH.read_text(encoding="utf-8"))["files"])
        splits_seen = set()
        domains_seen = set()
        answerable_by_split = {"development": 0, "validation": 0}
        refusal_by_split = {"development": 0, "validation": 0}
        has_must_not_cite = False
        valid_rows = []
        first_answerable_index = None

        for idx, case in enumerate(cases):
            split = case.get("split")
            self.assertIn(split, {"development", "validation"})
            splits_seen.add(split)
            domain = case.get("domain")
            self.assertIn(domain, EXPECTED_FAMILIES)
            domains_seen.add(domain)
            expect = case["expect"]
            for field in ("cite_all", "cite_any"):
                for source_path in expect.get(field, []):
                    self.assertIn(source_path, planned)
            if "must_not_cite" in expect:
                has_must_not_cite = True
            if expect.get("insufficient") is True:
                refusal_by_split[split] += 1
                valid_rows.append({
                    "id": case["id"],
                    "status": "abstained",
                    "reason": "offline_fixture",
                    "elapsed_ms": 10,
                    "usage": None,
                    "turn": {"hits": [], "completion": {"text": "Insufficient evidence."}},
                })
            else:
                answerable_by_split[split] += 1
                if first_answerable_index is None:
                    first_answerable_index = idx
                cited_paths = list(expect.get("cite_all", []))
                if not cited_paths and expect.get("cite_any"):
                    cited_paths = [expect["cite_any"][0]]
                hits = [
                    {
                        "source_path": source_path,
                        "text": (CORPUS_DIR / Path(*source_path.split("/"))).read_text(encoding="utf-8"),
                    }
                    for source_path in cited_paths
                ]
                valid_rows.append({
                    "id": case["id"],
                    "status": "completed",
                    "reason": "offline_fixture",
                    "elapsed_ms": 20,
                    "usage": {"input_tokens": 0, "output_tokens": 0},
                    "turn": {
                        "hits": hits,
                        "completion": {
                            "text": expect["exact_answers"][0],
                            "citations": [{"source_path": p} for p in cited_paths],
                        },
                    },
                })

        self.assertEqual(splits_seen, {"development", "validation"})
        self.assertEqual(domains_seen, EXPECTED_FAMILIES)
        self.assertGreaterEqual(answerable_by_split["development"], 1)
        self.assertGreaterEqual(answerable_by_split["validation"], 1)
        self.assertGreaterEqual(refusal_by_split["development"], 1)
        self.assertGreaterEqual(refusal_by_split["validation"], 1)
        self.assertTrue(has_must_not_cite)

        with TemporaryDirectory() as directory:
            raw_path = Path(directory) / "raw-valid.json"
            raw_path.write_text(
                json.dumps({"schema_version": 1, "run_id": "qa1-bundle-valid", "rows": valid_rows}),
                encoding="utf-8",
            )
            passed = subprocess.run(
                [sys.executable, "-B", str(CLI), "grade", "--key", str(KEY_PATH), "--raw", str(raw_path)],
                capture_output=True, text=True, timeout=10, check=False,
            )
            self.assertEqual(passed.returncode, 0, passed.stderr)
            report = json.loads(passed.stdout)
            self.assertEqual(report["summary"], {"passed": len(cases), "failed": 0, "not_run": 0})
            self.assertEqual(report["measures"]["citation_accuracy"]["status"], "pending_c11")
            self.assertEqual(report["measures"]["supported_statements"]["status"], "pending_c11")

            bad_rows = json.loads(json.dumps(valid_rows))
            bad_rows[first_answerable_index]["turn"]["completion"]["text"] = "987654321"
            bad_path = Path(directory) / "raw-bad.json"
            bad_path.write_text(
                json.dumps({"schema_version": 1, "run_id": "qa1-bundle-bad", "rows": bad_rows}),
                encoding="utf-8",
            )
            failed = subprocess.run(
                [sys.executable, "-B", str(CLI), "grade", "--key", str(KEY_PATH), "--raw", str(bad_path)],
                capture_output=True, text=True, timeout=10, check=False,
            )
            self.assertEqual(failed.returncode, 1, failed.stderr)
            failed_report = json.loads(failed.stdout)
            self.assertEqual(failed_report["summary"]["failed"], 1)

    def test_public_guide_and_authorized_roadmap_cell_exist_and_align(self):
        self.assertTrue(GUIDE_PATH.is_file(), f"missing public guide: {GUIDE_PATH}")
        guide_text = GUIDE_PATH.read_text(encoding="utf-8").lower()
        for expected in (
            "1.7.0",
            "development",
            "validation",
            "held-out",
            "conventional retrieval",
            "qa2",
            "c11",
            "qa4",
            "undecided",
        ):
            self.assertIn(expected, guide_text)

        docs_index = DOCS_INDEX.read_text(encoding="utf-8")
        self.assertIn("benchmark/README.md", docs_index)

        roadmap_lines = QUALITY_ROADMAP.read_text(encoding="utf-8").splitlines()
        qa1_rows = [line for line in roadmap_lines if line.startswith("| QA1 |")]
        qa2_rows = [line for line in roadmap_lines if line.startswith("| QA2 |")]
        qa4_rows = [line for line in roadmap_lines if line.startswith("| QA4 |")]
        self.assertEqual(len(qa1_rows), 1)
        self.assertNotIn("New `munarium-bench` repository", qa1_rows[0])
        self.assertIn("1.7.2", qa1_rows[0])
        self.assertEqual(len(qa2_rows), 1)
        self.assertIn("`munarium-bench`", qa2_rows[0])
        self.assertEqual(len(qa4_rows), 1)
        self.assertIn("`munarium-bench`", qa4_rows[0])

    def test_public_corpus_prefixes_give_every_fixture_one_disjoint_assignment(self):
        prefixes = ("policy/public/", "policy/restricted/", "manuals/", "tables/")
        for first in prefixes:
            for second in prefixes:
                if first != second:
                    self.assertFalse(first.startswith(second), f"{second} shadows {first}")
        result = subprocess.run(
            [
                sys.executable, "-B", str(CLI), "plan",
                "--corpus", str(CORPUS_DIR),
                "--inventory", str(INVENTORY_PATH),
                "--key", str(KEY_PATH),
            ],
            capture_output=True, text=True, timeout=10, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        planned = json.loads(result.stdout)
        counts = {prefix: 0 for prefix in prefixes}
        for source_path in planned:
            matched = [prefix for prefix in prefixes if source_path.startswith(prefix)]
            self.assertEqual(len(matched), 1, f"{source_path} matched {matched}")
            counts[matched[0]] += 1
        for prefix, count in counts.items():
            self.assertGreaterEqual(count, 1, f"no fixture under {prefix}")

    def test_public_guide_documents_raw_schema_usage_prefixes_limits_and_measure_rules(self):
        raw_text = GUIDE_PATH.read_text(encoding="utf-8")
        lowered = raw_text.lower()
        with self.subTest(item="D1 disjoint policy/public prefix"):
            self.assertIn("policy/public/", raw_text)
        with self.subTest(item="H2/D4 raw rows JSON array wording"):
            self.assertNotIn("keyed by each planned case", lowered)
            self.assertRegex(lowered, r"`rows`[^\n.]{0,80}\barray\b")
        with self.subTest(item="H3 usage both keys required"):
            self.assertNotIn("`usage` may contain", lowered)
            self.assertRegex(lowered, r"both[^\n.]{0,60}`input_tokens`[^\n.]{0,30}`output_tokens`")
        with self.subTest(item="D2/D3 portable lowercase path grammar"):
            self.assertIn("lowercase", lowered)
        with self.subTest(item="D5 hard-failed rows excluded from coverage"):
            self.assertRegex(lowered, r"exclud\w*[^\n.]{0,80}(citation|coverage|denominator|number)")
        with self.subTest(item="D6 512 distinct numeric tokens"):
            self.assertRegex(lowered, r"512[^\n.]{0,30}distinct[^\n.]{0,20}numeric")
        with self.subTest(item="D8 answer correctness numerator eligibility"):
            rows = [line for line in raw_text.splitlines() if line.startswith("| Answer correctness |")]
            self.assertEqual(len(rows), 1)
            answer_row = rows[0].lower()
            self.assertRegex(answer_row, r"hard[- ]fail")
            self.assertRegex(answer_row, r"citation|evidence check")


if __name__ == "__main__":
    unittest.main()
