# SPDX-License-Identifier: Apache-2.0
import unittest
from unittest.mock import patch
from pathlib import Path

import certify


class CertificationTest(unittest.TestCase):
    def test_native_platform_selection(self):
        self.assertEqual(certify.native_arch('x86_64'), 'amd64')
        self.assertEqual(certify.native_arch('aarch64'), 'arm64')
        with self.assertRaises(ValueError):
            certify.native_arch('unknown')

    def test_cross_architecture_fails_before_running_commands(self):
        with patch.object(certify.platform, 'machine', return_value='x86_64'), patch.object(certify, 'run') as run:
            with self.assertRaises(ValueError):
                certify.certify(Path('unused'), 'arm64', '1.5.1', 'a' * 40, Path('out'))
            run.assert_not_called()


if __name__ == '__main__':
    unittest.main()
