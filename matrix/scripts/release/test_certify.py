# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import certify


class CertificationTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.config = json.dumps({'os': 'linux', 'architecture': 'amd64'}).encode()
        self.config_digest = 'sha256:' + hashlib.sha256(self.config).hexdigest()
        self.audit = {'status': 'passed', 'revision': 'a' * 40, 'version': '1.5.0', 'digest': 'sha256:' + 'b' * 64,
                      'platforms': {'amd64': {'config': self.config_digest, 'image': 'image:test'}}}
        (self.root / 'audit.json').write_text(json.dumps(self.audit), encoding='utf-8')
        self.calls = []

    def tearDown(self):
        self.tmp.cleanup()

    def docker(self, *args, check=True):
        self.calls.append(args)
        if args[:2] == ('image', 'save'):
            path = Path(args[args.index('--output') + 1])
            with tarfile.open(path, 'w') as archive:
                for name, data in (('manifest.json', b'[{\"Config\":\"config.json\"}]'), ('config.json', self.config)):
                    info = tarfile.TarInfo(name); info.size = len(data); archive.addfile(info, io.BytesIO(data))
            return SimpleNamespace(returncode=0, stdout='')
        if args[0] == 'port':
            return SimpleNamespace(returncode=0, stdout='127.0.0.1:1234')
        if args[0] == 'run' and '--entrypoint' in args:
            return SimpleNamespace(returncode=1, stdout='')
        return SimpleNamespace(returncode=0, stdout='')

    def request(self, url, **kwargs):
        if url.endswith('/version'):
            return b'{"version":"1.5.0"}'
        if url.endswith('/openapi.json'):
            return b'{"info":{"version":"1.5.0"}}'
        return b'crm'

    def test_six_checks_and_cleanup(self):
        with patch.object(certify, 'docker', self.docker), patch.object(certify, 'request', self.request):
            certify.certify('amd64', self.root, self.root / 'result.json')
        result = json.loads((self.root / 'result.json').read_text())
        self.assertEqual(len(result['checks']), 6)
        self.assertEqual(sum(c[:2] == ('rm', '-fv') for c in self.calls), 2)
        self.assertTrue(any(c[:2] == ('network', 'rm') for c in self.calls))

    def test_pulled_image_is_checked_without_loading_archive(self):
        with patch.object(certify, "docker", self.docker), patch.object(certify, "request", self.request):
            certify.certify("amd64", self.root, self.root / "result.json", "example@sha256:123")
        self.assertFalse(any(c[0] == "load" for c in self.calls))
        self.assertTrue(any(c[:2] == ("image", "save") and c[-1] == "example@sha256:123" for c in self.calls))

    def test_bad_config_prevents_receipt_and_cleans_up(self):
        self.audit['platforms']['amd64']['config'] = 'sha256:' + 'f' * 64
        (self.root / 'audit.json').write_text(json.dumps(self.audit), encoding='utf-8')
        (self.root / "result.json").write_text("stale", encoding="utf-8")
        with patch.object(certify, 'docker', self.docker):
            with self.assertRaises(ValueError):
                certify.certify('amd64', self.root, self.root / 'result.json')
        self.assertFalse((self.root / 'result.json').exists())
        self.assertTrue(any(c[:2] == ('network', 'rm') for c in self.calls))

    def test_wrong_saved_platform_is_rejected(self):
        self.config = json.dumps({'os': 'linux', 'architecture': 'arm64'}).encode()
        with patch.object(certify, 'docker', self.docker):
            with self.assertRaisesRegex(ValueError, 'platform differs'):
                certify.saved_config_digest('image:test', 'amd64')


if __name__ == '__main__':
    unittest.main()
