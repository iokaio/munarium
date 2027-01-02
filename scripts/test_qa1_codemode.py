# SPDX-License-Identifier: Apache-2.0
"""Offline checks for the Code Mode extension of QA1."""

import json
from pathlib import Path
import subprocess
import sys
import unittest

CLI = Path(__file__).with_name("qa1_benchmark.py")


class FixtureTests(unittest.TestCase):
    def test_verify(self):
        run = subprocess.run([sys.executable, str(CLI), "cm-check"],
                             capture_output=True, text=True, timeout=60)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(json.loads(run.stdout)["questions"], 43)

    def test_missing_key(self):
        run = subprocess.run([sys.executable, str(CLI), "cm-check", "--key", "absent-key.json"],
                             capture_output=True, text=True, timeout=10)
        self.assertEqual(run.returncode, 2)
        self.assertIn("absent-key.json", run.stderr)


class GradingTests(unittest.TestCase):
    def test_final_answers(self):
        from qa1_codemode import grade

        key = {"answer": 1, "tolerance": 0}
        missing = {"answer": None, "tolerance": 0}
        correct = '{"standing":"answered","value":1}'
        refusal = '{"standing":"cannot_answer","value":null}'
        self.assertEqual(grade(correct, key), "right")
        self.assertEqual(grade(correct, missing), "wrong_confident")
        self.assertEqual(grade(refusal, key), "refused_wrongly")
        self.assertEqual(grade(refusal, missing), "refused_correctly")
        self.assertEqual(grade('{"standing":"unanswered","value":null}', missing), "unanswered")
        self.assertEqual(grade('{"standing":"uncertain","value":2}', key), "wrong_uncertain")
        self.assertEqual(grade('{"standing":"uncertain","value":1}', key), "right")
        self.assertEqual(grade("```json\n" + correct + "\n```", key), "right")
        self.assertEqual(grade("~~~json\n" + correct + "\n~~~", key), "unreadable")
        for raw in (correct + correct, '"' + correct + '"', correct + " or 2",
                    "No. " + correct, '{"standing":"answered","value":2,"value":1}',
                    correct[:-2] + "NaN}", correct[:-2] + "1,234.50}",
                    correct[:-2] + "−1}", "[" * 2000 + "]" * 2000,
                    refusal.replace("null", "1"), "1" * 50000, "{}", ""):
            self.assertEqual(grade(raw, key), "unreadable")
        for value in ("true", '"1 unit"', '"1.234,50"', "1e3", "[1]", "0.01"):
            self.assertEqual(grade(correct[:-2] + value + "}", key), "wrong_confident")

    def test_exact_types_order_and_tolerance(self):
        from qa1_codemode import grade

        for expected, actual, tolerance, result in (
            ([1, 2], [2, 1], 0, "wrong_confident"),
            ([1, 2], [1], 0, "wrong_confident"),
            ({"a": True}, {"a": 1}, 0, "wrong_confident"),
            ({"a": 1, "b": 2}, {"b": 2, "a": 1}, 0, "right"),
            ("90071992547409.93", "90071992547409.92", 0, "wrong_confident"),
            (1.23, 1.235, 0.005, "right"),
            (1.23, 1.2351, 0.005, "wrong_confident"),
        ):
            self.assertEqual(grade(json.dumps({"standing": "answered", "value": actual}),
                                   {"answer": expected, "tolerance": tolerance}), result)

    def test_tables(self):
        from qa1_oracle import decode
        from qa1_tables import SIZES, table

        self.assertEqual(SIZES, {"small": 240, "medium": 5000, "large": 100000, "wide": 27})
        data = table("small")
        self.assertEqual(data, table("small"))
        header, *rows = decode(data)
        self.assertIn('note, "dock"', header)
        self.assertTrue({None, "", " "} <= {r[8] for r in rows})
        self.assertTrue(any("\n" in r[8] for r in rows if r[8]))
        self.assertTrue(any(len(r[9]) > 3000 for r in rows))
        self.assertLess(len({r[1] for r in rows}), len(rows))
        self.assertNotEqual(f"{float(rows[0][6]):.2f}", rows[0][6])

    def test_numerically_identical_answers(self):
        from qa1_codemode import grade

        for expected, actual in ((1, "1"), ("1244.73", 1244.73), ([1, 2], ["1", 2])):
            self.assertEqual(grade(json.dumps({"standing": "answered", "value": actual}),
                                   {"answer": expected, "tolerance": 0}), "right")

    def test_partial_read(self):
        from qa1_sql import answers
        from qa1_tables import SIZES, table
        from qa1_codemode import KEY

        partial = answers({n: table(n) for n in SIZES}, edges_only=True)
        key = json.loads(KEY.read_text(encoding="utf-8"))
        for number in (15, 16, 17, 21, 22, 27, 28, 30, 31, 32, 33, 34):
            case = f"cm{number:02}"
            self.assertNotEqual(partial[case], key[case]["answer"], case)


class WideTests(unittest.TestCase):
    def test_wide_export(self):
        import csv
        import io
        import qa1_tables as tables

        names = tables.names("wide")
        self.assertEqual(len(set(names)), 300)
        self.assertLess(names.index("depot"), 5)
        self.assertGreater(names.index("cases loaded"), 290)
        self.assertEqual(len(tables.columns("wide")), 300)
        free, count = tables.wide_limit()
        self.assertEqual(len(free), 32 * 1024**2)
        from hashlib import sha256
        self.assertEqual(count, 25079)
        self.assertEqual(sha256(free).hexdigest(),
                         "51cacb9057422a1fed4d37145c299a0ab9b9e8e8a6a7f69dedb121cf88362236")
        self.assertTrue(free.startswith(tables.table("wide")))
        reader = csv.reader(io.StringIO(free.decode()), strict=True)
        self.assertEqual(next(reader), list(names))
        self.assertEqual([len(row) for row in reader], [300] * count)

    def test_inclusive_filter(self):
        import qa1_tables as tables
        from qa1_oracle import wide_answers

        answers = wide_answers(tables.table("wide"))
        selected = [dict(zip(tables.WIDE, row)) for row in tables.records("wide")
                    if int(row[0]) in answers["cm42"]]
        self.assertIn("43", {row["Bay 03 picks"] for row in selected})
        self.assertIn("2", {row["Bay 44 holds"] for row in selected})
