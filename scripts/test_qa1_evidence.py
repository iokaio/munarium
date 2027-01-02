# SPDX-License-Identifier: Apache-2.0
"""Controls for the public benchmark's offline citation and isolation checks."""

from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

import qa1_benchmark as qa1
import qa2_baseline as baseline

BUNDLE = baseline.BUNDLE
SCRIPT = Path(__file__).with_name("qa1_evidence.py")
PRESS = "manuals/mothbell-adjustment.md"
DELIVERY = "tables/larksedge-deliveries.md"


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bundle = self.root / "benchmark"
        shutil.copytree(BUNDLE, self.bundle)
        self.corpus = self.bundle / "corpus"
        self.keys = self.bundle / "answer-keys"
        self.key = qa1._read_json(self.keys / "answer-key.json")
        self.raw = {"schema_version": 1, "run_id": "constructed", "rows": []}
        self.turns = {}
        for case in self.key["cases"]:
            expect = case["expect"]
            paths = expect.get("cite_all", [])
            turn = {
                "hits": [self.hit(path) for path in paths],
                "completion": {
                    "text": expect.get("exact_answers", ["Insufficient evidence."])[0],
                    "citations": [{"source_path": p} for p in paths],
                },
            }
            self.turns[case["id"]] = turn
            self.raw["rows"].append({
                "id": case["id"], "status": "completed" if paths else "abstained",
                "reason": "constructed", "turn": turn,
            })
        self.press = self.turns["manual-dev-clearance"]

    def hit(self, path):
        return {"source_path": path, "text": (self.corpus / path).read_text(encoding="utf-8")}

    def check(self, code, *, audit=False):
        command = [sys.executable, "-B", str(SCRIPT), "--bundle", str(self.bundle)]
        if not audit:
            path = self.root / "raw.json"
            path.write_text(json.dumps(self.raw), encoding="utf-8")
            command.extend(["--raw", str(path)])
        result = subprocess.run(command, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, code, result.stderr or result.stdout)
        if code == 2:
            self.assertIn("invalid", result.stderr)
            self.assertFalse(result.stdout)
            return result.stderr
        report = json.loads(result.stdout)
        self.assertEqual(report["exit_code"], code)
        return report

    def test_public_answers_and_real_lexical_search(self):
        self.turns["tables-val-delivery"]["completion"]["text"] = "1250 kg"
        report = self.check(0)
        self.assertEqual(report["isolation"]["sources"], 7)
        self.assertEqual(report["isolation"]["queries"], 8)
        self.assertGreaterEqual(report["isolation"]["search_hits"], 8)
        self.assertEqual(report["isolation"]["saved_hits"], 6)
        for name in ("citation_accuracy", "supported_statements"):
            measure = report[name]
            self.assertEqual(measure["total"], 6)
            self.assertEqual(measure["supported"], 6)
            self.assertEqual(measure["share"], 1)
        self.assertEqual(report["qa1"]["summary"]["passed"], 8)

    def test_wrong_document_and_duplicate_reference(self):
        self.press["hits"].append(self.hit(DELIVERY))
        refs = self.press["completion"]["citations"]
        refs.extend([{"source_path": PRESS}, {"source_path": DELIVERY}])
        report = self.check(1)
        self.assertEqual(report["citation_accuracy"]["share"], 6 / 7)
        self.assertEqual(report["supported_statements"]["share"], 1)
        del refs[:2]
        self.assertEqual(self.check(1)["supported_statements"]["unsupported"], 1)

    def test_matching_number_or_value_does_not_establish_context(self):
        for identifier, fragment in [
            ("manual-dev-clearance", "3.5 mm"),
            ("tables-dev-stock", "| June | 41 | 19 |"),
            ("policy-dev-window", "12 business days"),
        ]:
            with self.subTest(identifier):
                hit = self.turns[identifier]["hits"][0]
                text, hit["text"] = hit["text"], fragment
                self.assertEqual(qa1.grade_results(self.key, self.raw)["exit_code"], 0)
                report = self.check(1)
                for name in ("citation_accuracy", "supported_statements"):
                    self.assertEqual(report[name]["unsupported"], 1)
                hit["text"] = text

    def test_wrong_revision_and_wrong_column(self):
        self.press["completion"]["text"] = "4.0 mm"
        self.turns["tables-dev-stock"]["completion"]["text"] = "41 bins"
        report = self.check(1)
        for name in ("citation_accuracy", "supported_statements"):
            self.assertEqual(report[name]["unsupported"], 2)
            self.assertEqual(report[name]["share"], 4 / 6)

    def test_unknown_prose_missing_and_explicitly_empty_citations(self):
        self.press["completion"]["text"] = "About 3.5 mm."
        report = self.check(1)  # QA1 still fails the exact-answer check.
        self.assertEqual(report["citation_accuracy"]["not_judged"], 1)
        self.assertEqual(report["supported_statements"]["judged"], 5)
        self.press["completion"] = {"text": "3.5 mm"}
        self.assertEqual(self.check(3)["supported_statements"]["not_judged"], 1)
        self.press["completion"]["citations"] = []
        self.assertEqual(self.check(1)["supported_statements"]["unsupported"], 1)

    def test_no_answers_and_no_runs_do_not_score_as_support(self):
        self.raw["rows"].clear()
        report = self.check(3)
        self.assertIsNone(report["citation_accuracy"]["share"])
        self.assertIsNone(report["supported_statements"]["share"])
        self.assertEqual(len(report["cases"]), 8)

    def test_bad_completion_and_failed_turn_are_not_credited(self):
        self.press["completion"] = ["3.5 mm"]
        self.assertEqual(self.check(1)["supported_statements"]["not_judged"], 1)
        self.raw["rows"][0]["status"] = "failed"
        self.assertEqual(self.check(1)["supported_statements"]["not_judged"], 2)

    def test_same_source_in_several_hits_and_changed_key(self):
        turn = self.turns["tables-val-delivery"]
        hit = turn["hits"][0]
        turn["hits"] = [dict(hit, text=line) for line in hit["text"].splitlines() if line]
        self.assertEqual(self.check(1)["supported_statements"]["unsupported"], 1)
        turn["hits"] = [dict(hit, text=part) for part in hit["text"].split("\n\n")]
        self.check(0)
        support = self.keys / "citation-support.json"
        key = qa1._read_json(support)
        key["cases"][0]["passages"] = ["Not in the reviewed source."]
        support.write_text(json.dumps(key), encoding="utf-8")
        self.check(2)

    def test_wrong_source_text_access_and_hash(self):
        hit = self.press["hits"][0]
        hit["source_content_hash"] = "0" * 64
        self.check(2)
        self.press["hits"] = [self.hit("policy/restricted/maintenance-brief.md")]
        message = self.check(2)
        self.assertIn("manual-dev-clearance", message)
        self.assertIn("policy/restricted/maintenance-brief.md", message)
        self.assertNotIn("18 April", message)
        self.press["hits"] = [{"source_path": DELIVERY, "text": "3.5"}]
        self.check(2)

    def test_renamed_key_can_be_found_by_search_but_fails_both_checks(self):
        inventory = self.bundle / "inventory.json"
        plan = qa1._read_json(inventory)
        alias = "manuals/service-notes.md"
        plan["files"].append(alias)
        inventory.write_text(json.dumps(plan), encoding="utf-8")
        for name in ("answer-key.json", "codemode.json", "citation-support.json"):
            with self.subTest(name):
                shutil.copyfile(self.keys / name, self.corpus / alias)
                documents, recipe, _, inputs = baseline.load_inputs(self.bundle)
                rows = baseline.run_cases(documents, recipe, inputs["cases"], None)
                self.assertTrue(any(h["source_path"] == alias for row in rows for h in row["turn"]["hits"]))
                self.check(2, audit=True)
                self.raw["rows"] = rows
                self.bundle = BUNDLE
                self.check(2)
                self.bundle = self.root / "benchmark"

    def test_null_input_differs_from_null_turn(self):
        row = self.raw["rows"][0]
        for status, code in (("failed", 1), ("unexecuted", 3)):
            row.update(status=status, turn=None)
            self.assertEqual(self.check(code)["qa1"]["cases"][0]["status"], status)
        self.raw = None
        self.check(2)

    def test_accepted_delivery_needs_the_intake_condition(self):
        turn = self.turns["tables-val-delivery"]
        hit = turn["hits"][0]
        turn["hits"] = [dict(hit, text=part) for part in hit["text"].split(
            "The figures\ncover delivered stock accepted at the intake desk."
        )]
        self.assertEqual(len(turn["hits"]), 2)
        self.assertEqual(self.check(1)["supported_statements"]["unsupported"], 1)

    def test_key_markers_are_refused_even_after_source_digest_update(self):
        path = self.corpus / PRESS
        original = path.read_bytes()
        support = self.keys / "citation-support.json"
        key = qa1._read_json(support)
        cm = qa1._read_json(self.bundle / "codemode/questions.json")[0]
        for marker in (self.key["cases"][0]["ask"], "manual-dev-clearance",
                       "exact_answers", cm["id"], cm["ask"], r"exact\u005fanswers"):
            with self.subTest(marker):
                path.write_bytes(original + marker.upper().replace(" ", "  \n").encode())
                key["source_sha256"][PRESS] = sha256(path.read_bytes()).hexdigest()
                support.write_text(json.dumps(key), encoding="utf-8")
                self.check(2, audit=True)

    def test_unlisted_file_hard_link_and_pasted_key_fragments(self):
        for name in ("answer-key.json", "notes.md"):
            extra = self.corpus / name
            shutil.copyfile(self.keys / "answer-key.json", extra)
            self.check(2, audit=True)
            extra.unlink()
        target = self.corpus / PRESS
        original = target.read_bytes()
        target.unlink()
        target.hardlink_to(self.keys / "answer-key.json")
        self.check(2, audit=True)
        target.unlink()
        case = self.key["cases"][0]
        for text in (json.dumps(case["expect"]), case["ask"] + " 12 business days"):
            target.write_bytes(original + text.encode())
            self.check(2, audit=True)


if __name__ == "__main__":
    unittest.main()
