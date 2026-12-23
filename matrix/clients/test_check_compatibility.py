# SPDX-License-Identifier: Apache-2.0
import copy
import json
import unittest
from unittest.mock import patch
from pathlib import Path

import check_compatibility as gate


class CompatibilityTests(unittest.TestCase):
    def setUp(self):
        self.record = json.loads(Path(__file__).with_name('compatibility.json').read_text(encoding='utf-8'))

    def test_client_versions_match_service(self):
        self.assertEqual(gate.matrix_target_problems(self.record), [])

    def test_different_or_newer_client_is_rejected(self):
        for version in ('1.6.1', '1.7.0', '1.5.3', 'invalid'):
            record = copy.deepcopy(self.record)
            record['clients']['matrix-dotnet']['version'] = version
            with self.subTest(version=version):
                self.assertTrue(any('client version must equal' in problem for problem in gate.matrix_target_problems(record)))

    def test_rust_client_version_drift_is_rejected(self):
        with patch.object(gate, 'rust_client_version', return_value='1.5.1'):
            self.assertTrue(any('matrix-rust' in problem for problem in gate.matrix_target_problems(self.record)))


if __name__ == '__main__':
    unittest.main()
