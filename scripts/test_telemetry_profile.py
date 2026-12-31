# SPDX-License-Identifier: Apache-2.0
"""The real checkout and isolated changes to the profile and its guide."""

import json
import tempfile
import unittest
from pathlib import Path

from check_telemetry_profile import PRODUCTS, ROOT, check


class TelemetryProfileTests(unittest.TestCase):
    def test_checkout(self):
        self.assertEqual(check(ROOT), [])

    def test_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            guide = root / "docs/reference/telemetry-profile.md"
            guide.parent.mkdir(parents=True)
            guide.write_text("| `log` | met | T3 | T2 | `example` |\n", encoding="utf-8")
            data = json.dumps({
                "version": 1,
                "products": PRODUCTS,
                "server_only": {},
                "rules": {"log": ["met", "T3", "T2"]},
                "spans": {p: ["example"] for p in PRODUCTS},
            }).encode()
            paths = [root / p / "telemetry-profile.json" for p in PRODUCTS]
            for path in paths:
                path.parent.mkdir()
                path.write_bytes(data)
            self.assertEqual(check(root), [])
            for path in paths:
                path.write_bytes(data + b" ")
                self.assertTrue(check(root), path)
                path.unlink()
                self.assertTrue(check(root), path)
                path.write_bytes(data)
            for states in ("met | met | T2", "T3 | T3 | T2"):
                guide.write_text(f"| `log` | {states} | `example` |\n", encoding="utf-8")
                self.assertTrue(check(root))
            guide.write_text("| `log` | met | T3 | T2 | `example` |\n", encoding="utf-8")
            for path in paths:
                path.write_bytes(data.replace(b'"server_only": {}', b'"server_only": {"console.legacy":"met"}'))
            self.assertTrue(check(root))
            for path in paths:
                path.write_bytes(data.replace(b'"version": 1', b'"version": 2'))
            self.assertIn("expected telemetry profile version 1", check(root))
