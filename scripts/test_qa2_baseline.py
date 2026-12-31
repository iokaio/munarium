# SPDX-License-Identifier: Apache-2.0
"""Offline tests for the lexical comparison arm and paired QA1 grades."""

from decimal import Decimal
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from frozen_eval import digest, seal
import qa1_benchmark as qa1
import qa2_baseline as baseline

BUNDLE = Path(__file__).resolve().parents[1] / "docs" / "benchmark"
KEY = BUNDLE / "answer-keys" / "answer-key.json"


class Retrieval(unittest.TestCase):
    def test_permissions_precede_frequency_counts_and_ranking(self):
        recipe = json.loads((BUNDLE / "recipe.json").read_bytes())
        public = {"level": 0, "compartments": []}
        reader = {"level": 1, "compartments": ["maintenance-planning"]}
        recipe.update(top_k=3, collections={"open/": public, "closed/": reader})
        docs = {"open/one.md": b"pebble pebble\n", "open/two.md": b"pebble\n"}
        restricted = "closed/secret.md"
        more = docs | {restricted: b"pebble pebble pebble pebble\n"}
        self.assertEqual(baseline.rank(more, "pebble", reader, recipe)[0].path, restricted)
        expected = baseline.rank(docs, "pebble", public, recipe)
        self.assertEqual([hit.path for hit in expected], sorted(docs))
        # N = df = 2 and average token count = 1.5 for the public caller.
        idf = (Decimal(6) / 5).ln()
        self.assertAlmostEqual(expected[0].score, idf * Decimal("4.4") / Decimal("3.5"))
        for level, compartments in [(0, []), (0, ["maintenance-planning"]), (1, [])]:
            caller = {"level": level, "compartments": compartments}
            with patch.object(baseline, "tokens", wraps=baseline.tokens) as tokenize:
                self.assertEqual(baseline.rank(more, "pebble", caller, recipe), expected)
                self.assertNotIn("pebble pebble pebble pebble\n",
                                 [call.args[0] for call in tokenize.call_args_list])

    def test_ties_top_k_and_offsets(self):
        recipe = json.loads((BUNDLE / "recipe.json").read_bytes())
        recipe.update(chunk_chars=4, top_k=2)
        docs = {"tables/b.md": b"sun", "manuals/a.md": b"sun.sun!sun?"}
        hits = baseline.rank(docs, "SUN", {"level": 0, "compartments": []}, recipe)
        self.assertEqual([hit.text for hit in hits], ["sun.", "sun!"])

    def test_empty_results(self):
        recipe = json.loads((BUNDLE / "recipe.json").read_bytes())
        public = {"level": 0, "compartments": []}
        for query in ["...", "moon"]:
            self.assertEqual(baseline.rank({"manuals/a.md": b"sun"}, query, public, recipe), [])
        self.assertEqual(baseline.rank({}, "moon", public, recipe), [])
        self.assertEqual(baseline.rank({"manuals/a.md": b"..."}, "moon", public, recipe), [])

    def test_budget_cuts_last_chunk_in_code_points(self):
        recipe = json.loads((BUNDLE / "recipe.json").read_bytes())
        recipe.update(chunk_chars=7, context_chars=12)
        docs = {"manuals/a.md": "red αβ red γδ red εζ ".encode()}
        hits = baseline.retrieve(docs, "red", {"level": 0, "compartments": []}, recipe)
        self.assertEqual([hit["text"] for hit in hits], ["red αβ ", "red γ"])


class PublicInputs(unittest.TestCase):
    def test_questions_are_the_exact_public_projection(self):
        cases = json.loads(KEY.read_bytes())["cases"]
        questions = BUNDLE / "questions.json"
        self.assertTrue(questions.is_file(), "missing answer-free questions")
        self.assertEqual(json.loads(questions.read_bytes()), {
            "schema_version": 1,
            "cases": [{k: case[k] for k in ("id", "ask", "caller")} for case in cases],
        })


class Runs(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bundle = self.root / "benchmark"
        shutil.copytree(BUNDLE, self.bundle)
        self.key = self.bundle / "answer-keys" / "answer-key.json"

    def invoke(self, name, *options, cwd=None, expected=0):
        output = self.root / name
        result = subprocess.run(
            [sys.executable, "-B", baseline.__file__, output, "--bundle", self.bundle, *options],
            cwd=cwd, capture_output=True, timeout=10,
        )
        self.assertEqual(result.returncode, expected, result.stderr)
        if expected == 2:
            self.assertFalse(output.exists())
            return result.stderr.decode()
        for filename in ("raw.json", "record.json"):
            self.assertTrue((output / filename).is_file(), f"missing {filename}")
        return output

    def test_public_run_is_portable_and_grades_without_key_at_retrieval(self):
        key = json.loads(self.key.read_bytes())
        self.key.write_text("unreadable as JSON", encoding="utf-8")
        first = self.invoke("first")
        second = self.invoke("second", cwd=self.root)
        for name in ["raw.json", "record.json"]:
            data = (first / name).read_bytes()
            self.assertEqual(data, (second / name).read_bytes())
            self.assertNotIn(b"\r", data)
        raw = json.loads((first / "raw.json").read_bytes())
        self.assertEqual(len(raw["rows"]), 8)
        self.assertTrue(all("completion" not in row["turn"] for row in raw["rows"]))
        paths = {row["id"]: [hit["source_path"] for hit in row["turn"]["hits"]]
                 for row in raw["rows"]}
        restricted = "policy/restricted/maintenance-brief.md"
        self.assertNotIn(restricted, paths["policy-val-target-public"])
        self.assertEqual(paths["policy-val-target-maintenance"][0], restricted)
        grade = qa1.grade_results(key, raw)
        self.assertEqual(grade["exit_code"], 3)
        self.assertEqual(grade["summary"]["not_run"], 8)
        self.assertTrue(all(c["answer_outcome"] == "not_run" for c in grade["cases"]))

    def test_only_metadata_is_used_for_the_key(self):
        original = Path.open

        def guard(path, *args, **kwargs):
            self.assertNotEqual(path.resolve(), self.key.resolve())
            return original(path, *args, **kwargs)

        with patch.object(Path, "open", guard):
            baseline.load_inputs(self.bundle)

    def test_plan_refusals(self):
        inventory = self.bundle / "inventory.json"
        for path in ("manuals/answer-key.md", "manuals/./a.md"):
            inventory.write_text(json.dumps({"schema_version": 1, "files": [path]}))
            error = self.invoke("bad", expected=2)
            self.assertIn("corpus path", error)

    def test_corpus_and_recipe_hash_the_original_bytes(self):
        def identities(name):
            record = json.loads((self.invoke(name) / "record.json").read_bytes())
            return record["corpus"], record["recipe"]

        corpus, recipe = identities("one")
        path = self.bundle / "corpus" / "manuals" / "fernwick-display.md"
        path.write_bytes(path.read_bytes().replace(b"\n", b"\r\n"))
        changed, same = identities("two")
        self.assertNotEqual(corpus, changed)
        self.assertEqual(recipe, same)
        path = self.bundle / "recipe.json"
        path.write_bytes(path.read_bytes() + b"\n")
        same, new = identities("three")
        self.assertEqual(same, changed)
        self.assertNotEqual(recipe, new)
        self.assertEqual(new, "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest())

    def test_fixed_responder(self):
        directory = self.invoke("generation", "--fixed")
        raw = json.loads((directory / "raw.json").read_bytes())
        for row in raw["rows"]:
            self.assertEqual(row["turn"]["completion"], {"text": "Offline fixture."})
            self.assertIsNone(row["usage"])
            self.assertIsNone(row["elapsed_ms"])

    def test_responder_failure_and_interruption_keep_planned_rows(self):
        with patch.object(baseline, "fixed_response", side_effect=[ValueError(), KeyboardInterrupt()]):
            output = self.root / "partial"
            baseline.run(self.bundle, output, fixed=True)
        record = json.loads((output / "record.json").read_bytes())
        rows = json.loads((output / "raw.json").read_bytes())["rows"]
        self.assertEqual([r["status"] for r in rows], ["failed", "interrupted"] + ["unexecuted"] * 6)
        self.assertEqual(record["failed"], [rows[0]["id"]])
        self.assertEqual(record["unrun"], [row["id"] for row in rows[1:]])

    def test_corpus_key_overlap_and_key_alias(self):
        alias = self.bundle / "corpus" / "manuals" / "fernwick-display.md"
        alias.unlink()
        alias.hardlink_to(self.key)
        self.assertIn("aliased input", self.invoke("alias", expected=2))
        with self.assertRaisesRegex(ValueError, "corpus and answer key directory overlap"):
            baseline.load_documents(self.bundle, self.bundle / "inventory.json", self.key, {})


class Comparison(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.cli = Path(__file__).with_name("qa2_compare.py")
        self.left = self.root / "baseline"
        self.right = self.root / "server"
        baseline.run(BUNDLE, self.left, False)
        self.right.mkdir()
        raw = json.loads((self.left / "raw.json").read_bytes())
        raw["run_id"] = "synthetic-server"
        self.missing = raw["rows"].pop()["id"]
        raw["rows"][0].update(status="failed", reason="fixture_failure")
        record = json.loads((self.left / "record.json").read_bytes())
        record.update(arm="server", raw=digest(raw), recipe=digest("server-fixture"),
                      failed=[raw["rows"][0]["id"]], unrun=[self.missing])
        baseline.save(self.right / "record.json", reseal(record))
        baseline.save(self.right / "raw.json", raw)

    def command(self, *args, expected=0):
        result = subprocess.run([sys.executable, "-B", self.cli, *args],
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, expected, result.stderr)
        if expected == 2:
            self.assertFalse(result.stdout)
            return result.stderr.decode()
        return result.stdout

    def grades(self):
        for directory in (self.left, self.right):
            self.command("grade", directory)
        return self.left / "graded.json", self.right / "graded.json"

    def test_compare_shows_missing_separately_from_pending_and_failed(self):
        left, right = self.grades()
        result = json.loads(self.command("compare", left, right))
        self.assertNotEqual(result["baseline"]["recipe"], result["server"]["recipe"])
        self.assertEqual(result["server"]["recipe"], digest("server-fixture"))
        self.assertEqual(result["baseline"]["executed"], 8)
        self.assertEqual(result["server"]["executed"], 6)
        self.assertEqual(result["server"]["missing"], [self.missing])
        self.assertEqual(result["server"]["summary"]["failed"], 1)
        self.assertEqual(result["cases"][-1]["server"]["status"], "unexecuted")
        self.assertEqual(result["cases"][-1]["baseline"]["answer_outcome"], "not_run")
        self.assertNotIn("winner", result)
        self.assertNotIn("threshold", result)

    def test_mismatches_and_changed_grades_are_refused(self):
        left, right = self.grades()
        for field in ["corpus", "caller", "ask", "cases", "grader", "key", "arm",
                      "responder", "scorecard"]:
            with self.subTest(field=field):
                grade = json.loads(right.read_bytes())
                run = grade["record"]
                if field == "caller":
                    run["cases"][0]["caller"]["level"] = 1
                elif field == "ask":
                    run["cases"][0]["ask"] += " changed"
                elif field == "cases":
                    run["cases"].pop()
                elif field == "arm":
                    run["arm"] = "baseline"
                elif field == "responder":
                    run["responder"] = "fixed-v1"
                elif field == "corpus":
                    run["corpus"] = digest("different")
                elif field == "scorecard":
                    grade[field]["summary"]["passed"] = 8
                else:
                    grade[field] = digest("different")
                grade["record"] = reseal(run)
                changed = self.root / (field + ".json")
                baseline.save(changed, reseal(grade))
                error = self.command("compare", left, changed, expected=2)
                self.assertIn("cases" if field in ("caller", "ask") else field, error)

    def test_evidence_run_cannot_include_a_completion(self):
        path = self.right / "raw.json"
        raw = json.loads(path.read_bytes())
        raw["rows"][1]["turn"]["completion"] = {"text": "unexpected"}
        path.write_text(json.dumps(raw))
        record_path = self.right / "record.json"
        record = json.loads(record_path.read_bytes())
        record["raw"] = digest(raw)
        record_path.write_text(json.dumps(reseal(record)))
        self.assertIn("responder", self.command("grade", self.right, expected=2))

    def test_grade_refuses_changed_raw(self):
        path = self.left / "raw.json"
        raw = json.loads(path.read_bytes())
        raw["rows"].pop()
        path.write_text(json.dumps(raw))
        self.assertIn("raw", self.command("grade", self.left, expected=2))


def reseal(record):
    return seal(record["kind"], **{k: v for k, v in record.items()
                                   if k not in {"kind", "schema_version", "id"}})
