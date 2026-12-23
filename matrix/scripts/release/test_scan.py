# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
import tempfile
from pathlib import Path
from unittest.mock import patch
import tarfile
import unittest
from scan import scanner_binary, scan


class ScannerTests(unittest.TestCase):
    def test_checksum_and_archive_shape(self):
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode='w:gz') as tar:
            info = tarfile.TarInfo('trivy'); info.size = 4
            tar.addfile(info, io.BytesIO(b'test'))
        raw = archive.getvalue()
        self.assertEqual(scanner_binary(raw, hashlib.sha256(raw).hexdigest()), b'test')
        with self.assertRaises(ValueError):
            scanner_binary(raw, '0' * 64)
        with self.assertRaises(tarfile.ReadError):
            scanner_binary(b'not tar', hashlib.sha256(b'not tar').hexdigest())

    def test_failed_download_removes_stale_receipt(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "audit.json").write_text(json.dumps({"status": "passed", "platforms": {"amd64": {}}}), encoding="utf-8")
            output = root / "scan.json"
            output.write_text("stale", encoding="utf-8")
            with patch("scan.urllib.request.urlopen", side_effect=OSError("offline")):
                with self.assertRaises(OSError):
                    scan("amd64", root, output)
            self.assertFalse(output.exists())


if __name__ == '__main__':
    unittest.main()
