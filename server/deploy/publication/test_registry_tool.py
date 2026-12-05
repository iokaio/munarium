# SPDX-License-Identifier: Apache-2.0
import hashlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import registry_tool


class RegistryToolTest(unittest.TestCase):
    def test_checksum_controls_installation(self):
        payload = b'test tool'
        with tempfile.TemporaryDirectory() as d, patch.object(registry_tool.urllib.request, 'urlopen') as urlopen:
            urlopen.return_value.__enter__.return_value.read.return_value = payload
            with patch.dict(registry_tool.CHECKSUMS, {'amd64': hashlib.sha256(payload).hexdigest()}):
                path = Path(d) / 'regctl'
                registry_tool.install('amd64', path)
                self.assertEqual(path.read_bytes(), payload)
            with patch.dict(registry_tool.CHECKSUMS, {'amd64': '0' * 64}), self.assertRaises(ValueError):
                registry_tool.install('amd64', Path(d) / 'invalid')


if __name__ == '__main__':
    unittest.main()
