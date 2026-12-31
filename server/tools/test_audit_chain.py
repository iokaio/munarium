# SPDX-License-Identifier: Apache-2.0
import hashlib
import json
import subprocess
import sys
import unittest
from pathlib import Path


class AuditChain(unittest.TestCase):
    def test_gaps_changes_retries_and_truncation(self):
        previous = "0" * 64
        batches = []
        for n in (1, 2, 3):
            doc = dict(version=1, number=n, previous=previous, records=[{"status": 200}], hash="0" * 64)
            previous = hashlib.sha256(json.dumps(doc).encode()).hexdigest()
            doc["hash"] = previous
            batches.append(json.dumps(doc).encode())
        a, b, c = batches
        for parts, status, message in [
            ([a, b, b, c], 0, "complete through batch 3"),
            ([a, c], 1, "missing batch 2"),
            ([a, b.replace(b"200", b"201", 1), c], 1, "changed batch 2"),
            ([a, b, c[:-1]], 1, "invalid document at line 3"),
            ([a, b, a], 1, "out of order"),
            ([], 1, "no batches"),
        ]:
            with self.subTest(message=message):
                result = subprocess.run(
                    [sys.executable, str(Path(__file__).with_name("check_audit_chain.py"))],
                    input=b"\n".join(parts), capture_output=True,
                )
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertIn(message, result.stdout.decode())


if __name__ == "__main__":
    unittest.main()
