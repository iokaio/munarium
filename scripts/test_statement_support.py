# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the two frozen support measures."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class StatementSupportTests(unittest.TestCase):
    def test_frozen_scores(self):
        script = Path(__file__).with_name("statement_support.py")
        root = script.parents[1] / "docs/benchmark/statement-support"
        self.assertTrue((root / "cases.json").is_file(), "frozen labeled set missing")
        self.assertTrue(script.is_file(), "recorded-score command missing")
        cases = json.loads((root / "cases.json").read_text(encoding="utf-8"))
        measured = [case for case in cases if case["split"] == "measure"]
        scores = {c["id"]: 1 if c["label"] == "supported" else 0 for c in measured}
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "scores.json"

            def run(expected):
                path.write_text(json.dumps(scores), encoding="utf-8")
                result = subprocess.run(
                    [sys.executable, str(script), str(path), "--weak", "0.2", "--supported", "0.8"],
                    text=True, capture_output=True, check=False,
                )
                self.assertEqual(result.returncode, expected, result.stderr)
                if expected != 2:
                    return json.loads(result.stdout)
                return None

            self.assertEqual(run(0)["outcome"], "pass")
            negatives = [key for key, score in scores.items() if not score]
            positives = [key for key, score in scores.items() if score]
            scores[negatives[0]] = 0.8
            self.assertEqual(run(0)["false_support"], 0.05)
            scores[negatives[1]] = 0.81
            self.assertEqual(run(1)["outcome"], "miss")
            scores[negatives[1]] = 0.2
            scores[positives[0]] = 0.19
            self.assertEqual(run(0)["retained_support"], 0.8)
            scores[positives[1]] = -0.1
            self.assertEqual(run(1)["outcome"], "miss")
            scores[positives[1]] = float("nan")
            run(2)
            del scores[positives[1]]
            run(2)
            scores[positives[1]] = True
            run(2)
            scores[positives[1]] = 0.2
            scores["unexpected"] = 0
            run(2)
