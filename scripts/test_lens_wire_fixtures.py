#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Verify parity between Lens wire fixture sources and Server's vendored copy."""
from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TOOL = ROOT / "lens" / "scripts" / "wire_fixtures.py"
VENDORED = (
    ROOT
    / "server"
    / "src"
    / "munarium-providers"
    / "tests"
    / "fixtures"
    / "lens-wire-v1"
)


def run_check(target: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-B", str(TOOL), "--check", str(target)],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )


class LensWireFixtureParityTests(unittest.TestCase):
    def test_server_vendored_copy_matches_lens_source(self) -> None:
        result = run_check(VENDORED)
        self.assertEqual(
            result.returncode,
            0,
            f"vendored Lens wire fixtures drifted from Lens source:\n{result.stdout}{result.stderr}",
        )

    def test_check_reports_changed_missing_and_extra_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def copy_vendored(name: str) -> Path:
                dest = root / name
                shutil.copytree(VENDORED, dest)
                return dest

            with self.subTest("changed"):
                copy = copy_vendored("changed")
                routes = copy / "routes.json"
                routes.write_bytes(routes.read_bytes() + b" ")
                result = run_check(copy)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("MODIFIED routes.json", result.stdout + result.stderr)

            with self.subTest("missing"):
                copy = copy_vendored("missing")
                (copy / "refusals.json").unlink()
                result = run_check(copy)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("MISSING refusals.json", result.stdout + result.stderr)

            with self.subTest("extra"):
                copy = copy_vendored("extra")
                (copy / "extra.json").write_text("{}\n", encoding="utf-8")
                result = run_check(copy)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("UNLISTED extra.json", result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
