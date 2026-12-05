# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

from oci_layout import extracted_layout


def fixture(path, extra=(), corrupt_blob=False):
    data = b'{"schemaVersion":2,"manifests":[]}'
    digest = 'sha256:' + hashlib.sha256(data).hexdigest()
    root = {'schemaVersion': 2, 'manifests': [{'digest': digest, 'size': len(data), 'annotations': {'org.opencontainers.image.ref.name': 'candidate'}}]}
    with tarfile.open(path, 'w') as tar:
        for name, content in [('index.json', json.dumps(root).encode()), ('oci-layout', b'{"imageLayoutVersion":"1.0.0"}'), ('blobs/sha256/' + digest[7:], b'bad' if corrupt_blob else data)]:
            member = tarfile.TarInfo(name)
            member.uid = 12345
            member.gid = 12345
            member.mode = 0o000
            member.size = len(content)
            tar.addfile(member, io.BytesIO(content))
        for member in extra:
            tar.addfile(member, io.BytesIO(b'x' * member.size) if member.isfile() else None)
    return digest


class LayoutTest(unittest.TestCase):
    def test_extracts_owned_files_and_checks_audited_digest(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / 'candidate.tar'
            digest = fixture(archive)
            with extracted_layout(archive, digest) as root:
                self.assertEqual(json.loads((root / 'index.json').read_text())['manifests'][0]['digest'], digest)
                self.assertTrue((root / 'blobs' / 'sha256' / digest[7:]).is_file())
                self.assertTrue((root / 'index.json').stat().st_mode & 0o400)
            self.assertFalse(root.exists())
            with self.assertRaisesRegex(ValueError, 'differs from audit'):
                with extracted_layout(archive, 'sha256:' + 'f' * 64):
                    pass
            fixture(archive, corrupt_blob=True)
            with self.assertRaisesRegex(ValueError, 'blob digest mismatch'):
                with extracted_layout(archive, digest):
                    pass

    def test_rejects_unsafe_members(self):
        cases = []
        for name in ('../escape', '/absolute', 'safe/../../escape', 'C:/outside', r'safe\escape'):
            item = tarfile.TarInfo(name)
            item.size = 1
            cases.append(item)
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE, tarfile.FIFOTYPE):
            item = tarfile.TarInfo('unsafe')
            item.type = kind
            item.linkname = '../../escape'
            cases.append(item)
        duplicate = tarfile.TarInfo('./index.json')
        duplicate.size = 1
        cases.append(duplicate)
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / 'candidate.tar'
            for item in cases:
                digest = fixture(archive, [item])
                with self.subTest(name=item.name, kind=item.type), self.assertRaises(ValueError):
                    with extracted_layout(archive, digest):
                        pass


if __name__ == '__main__':
    unittest.main()
