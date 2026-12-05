# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import scanner


class ScannerTest(unittest.TestCase):
    def test_checksum_and_binary_extraction(self):
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode='w:gz') as archive:
            content = b'fixture binary'
            member = tarfile.TarInfo('trivy')
            member.size = len(content)
            archive.addfile(member, io.BytesIO(content))
        payload = data.getvalue()
        digest = hashlib.sha256(payload).hexdigest()
        with tempfile.TemporaryDirectory() as d, patch.object(scanner.urllib.request, 'urlopen') as urlopen:
            urlopen.return_value.__enter__.return_value.read.return_value = payload
            output = Path(d) / 'trivy'
            with patch.dict(scanner.ARCHIVES, {'amd64': ('Linux-64bit', digest)}):
                scanner.install('amd64', output)
            self.assertEqual(output.read_bytes(), b'fixture binary')
            with patch.dict(scanner.ARCHIVES, {'arm64': ('Linux-ARM64', '0' * 64)}):
                with self.assertRaises(ValueError):
                    scanner.install('arm64', Path(d) / 'bad')
                self.assertFalse((Path(d) / 'bad').exists())


if __name__ == '__main__':
    unittest.main()
