# SPDX-License-Identifier: Apache-2.0
"""Offline controls for the restore drill. They need neither Docker nor Server."""

import contextlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import restore_drill as drill

GONE = {"kind": "evidence", "tenant": "drill", "id": "ev-1", "result": "missing"}


class FakeServer:
    """Writes the report that `object-check` would write."""

    def __init__(self, status, rows):
        self.status, self.rows = status, rows

    def command(self, *args):
        report = Path(args[args.index("--report") + 1])
        report.mkdir()
        lines = "".join(json.dumps(row) + "\n" for row in self.rows)
        (report / "objects.jsonl").write_text(lines, "utf-8")
        (report / "state.json").write_text('{"counts": {}}', "utf-8")
        return subprocess.CompletedProcess(args, self.status, "", "")


class Check(unittest.TestCase):
    def check(self, status, rows, want_status, want):
        with tempfile.TemporaryDirectory() as root:
            server = FakeServer(status, rows)
            report = Path(root) / "report"
            drill.check(server, report, "digest", {}, want_status, want)

    def test_only_the_expected_objects_and_status_pass(self):
        want = [("evidence", "ev-1", "missing")]
        self.check(1, [GONE], 1, want)
        lost = {**GONE, "kind": "original", "id": "src-9"}
        for status, rows in (
            (1, [GONE, lost]),  # one loss more
            (1, []),  # the loss was not seen
            (0, [GONE]),  # seen, but the command did not fail
            (3, [GONE]),  # the check did not finish
        ):
            with self.subTest(status=status, rows=rows):
                with self.assertRaises(drill.Failed):
                    self.check(status, rows, 1, want)

    def test_a_command_that_refused_to_start_is_a_failure(self):
        class Refused:
            def command(self, *args):
                return subprocess.CompletedProcess(args, 2, "", "no database")

        with self.assertRaisesRegex(drill.Failed, "no database"):
            drill.check(Refused(), Path("nowhere"), "digest", {}, 0, [])


class Run(unittest.TestCase):
    def run_main(self, body):
        """`main` with `drill` replaced, and every Docker command recorded."""
        commands = []

        def docker(self, *args, check=True):
            commands.append(args)
            return ""

        with tempfile.TemporaryDirectory() as root:
            server = Path(root) / "server"
            server.write_bytes(b"binary")
            receipt = Path(root) / "receipt.json"
            args = ["--server", str(server), "--receipt", str(receipt)]
            args += ["--work", str(Path(root) / "work")]
            quiet = io.StringIO()
            with (
                patch.object(drill, "drill", body),
                patch.object(drill.Postgres, "docker", docker),
                contextlib.redirect_stdout(quiet),
                contextlib.redirect_stderr(quiet),
            ):
                status = drill.main(args)
            left = list((Path(root) / "work").iterdir())
            return status, json.loads(receipt.read_text("utf-8")), commands, left

    def test_a_failed_step_fails_the_run_and_keeps_the_files(self):
        def body(args, work, database, server, steps, facts):
            database.volume("live")
            with steps.step("copy", restore=True):
                pass
            with steps.step("replay", restore=True):
                raise drill.Failed("no log")

        status, receipt, commands, left = self.run_main(body)
        self.assertEqual(status, 1)
        self.assertFalse(receipt["passed"])
        self.assertEqual(receipt["error"], "no log")
        self.assertEqual([row["ok"] for row in receipt["steps"]], [True, False])
        # A time of a restore that did not succeed is no restore time.
        self.assertNotIn("restore_seconds", receipt)
        self.assertEqual(len(left), 1)
        # Only the volume that this run made is removed.
        made = commands[0][-1]
        self.assertEqual(commands[1:], [("volume", "rm", made)])

    def test_a_passed_run_leaves_nothing_but_the_receipt(self):
        def body(args, work, database, server, steps, facts):
            with steps.step("load"):
                pass
            with steps.step("copy", restore=True):
                pass
            facts["database_bytes"] = 7

        status, receipt, commands, left = self.run_main(body)
        self.assertEqual((status, commands, left), (0, [], []))
        self.assertTrue(receipt["passed"])
        self.assertEqual(receipt["database_bytes"], 7)
        self.assertEqual(receipt["restore_seconds"], receipt["steps"][1]["seconds"])


class Input(unittest.TestCase):
    def test_wrong_input_is_refused_before_anything_starts(self):
        here = str(Path(__file__))
        good = ["--server", here, "--receipt", "a-receipt-that-is-not-there"]
        self.assertEqual(drill.arguments(good).documents, 200)
        for bad in (
            ["--server", "missing", "--receipt", "new"],
            ["--server", here, "--receipt", here],
            [*good, "--documents", "1"],
            [*good, "--setting", "NO_VALUE"],
            [*good, "--cleanup", "missing.py"],
        ):
            with self.subTest(bad=bad), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit):
                    drill.arguments(bad)

    def test_content_repeats_and_a_revision_differs(self):
        self.assertEqual(drill.content(3, 64), drill.content(3, 64))
        self.assertNotEqual(drill.content(3, 64), drill.content(3, 64, 1))


if __name__ == "__main__":
    unittest.main()
