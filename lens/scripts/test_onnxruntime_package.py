# SPDX-License-Identifier: Apache-2.0
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import onnxruntime_package as package


class PackageTest(unittest.TestCase):
    def test_verified_package_extracts_only_selected_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / 'fixture.nupkg'
            with zipfile.ZipFile(archive, 'w') as bundle:
                bundle.writestr('fixture.nuspec', '<package><metadata><id>fixture</id><version>1.31.0</version></metadata></package>')
                bundle.writestr('runtimes/win-x64/native/onnxruntime.dll', b'fixture')
                bundle.writestr('runtimes/win-x64/native/onnxruntime_providers_shared.dll', b'provider')
                bundle.writestr('ThirdPartyNotices.txt', b'notices')
                bundle.writestr('LICENSE', b'license')
                bundle.writestr('../outside', b'not extracted')
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            with patch.dict(package.PACKAGES, {'cpu': ('fixture', digest)}):
                package.install('cpu', 'win-x64', root / 'out', archive, save_package=root / 'saved.nupkg')
            self.assertEqual((root / 'out' / 'onnxruntime.dll').read_bytes(), b'fixture')
            self.assertEqual((root / 'saved.nupkg').read_bytes(), archive.read_bytes())
            self.assertFalse((root / 'outside').exists())

    def test_bad_hash_and_unsupported_platform_refuse_before_extraction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / 'fixture.nupkg'
            archive.write_bytes(b'invalid')
            with self.assertRaisesRegex(ValueError, 'SHA-256'):
                package.install('cpu', 'win-x64', root / 'out', archive, save_package=root / 'saved.nupkg')
            self.assertFalse((root / 'out').exists())
            self.assertFalse((root / 'saved.nupkg').exists())
            with self.assertRaisesRegex(ValueError, 'unsupported'):
                package.install('cuda', 'win-x64', root / 'out', archive)

    def test_wrong_package_version_refuses_before_extraction(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / 'fixture.nupkg'
            with zipfile.ZipFile(archive, 'w') as bundle:
                bundle.writestr('fixture.nuspec', '<package><metadata><id>fixture</id><version>0.0.0</version></metadata></package>')
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            with patch.dict(package.PACKAGES, {'cpu': ('fixture', digest)}):
                with self.assertRaisesRegex(ValueError, 'identity'):
                    package.install('cpu', 'win-x64', root / 'out', archive)
            self.assertFalse((root / 'out').exists())


if __name__ == '__main__':
    unittest.main()
