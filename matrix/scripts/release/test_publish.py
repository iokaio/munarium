# SPDX-License-Identifier: Apache-2.0
import hashlib
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import publish
from evidence import CHECKS
from preflight import check_version


class PublishTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.archive = Path(self.tmp.name) / 'image.tar'
        self.signature = Path(self.tmp.name) / 'signature.json'
        self.archive.write_bytes(b'archive')
        self.digest = 'sha256:' + 'b' * 64
        self.audit = {'status': 'passed', 'revision': 'a' * 40, 'version': '1.5.1', 'digest': self.digest,
                      'archive_sha256': hashlib.sha256(b'archive').hexdigest(),
                      'platforms': {a: {'config': 'sha256:' + ('c' if a == 'amd64' else 'd') * 64} for a in ('amd64', 'arm64')}}
        self.source = {'status': 'passed', 'revision': self.audit['revision'], 'version': self.audit['version'], 'workflow_runs': [1]}
        self.receipts = {}
        for arch in ('amd64', 'arm64'):
            common = {'status': 'passed', 'revision': self.audit['revision'], 'digest': self.digest, 'architecture': arch, 'config': self.audit['platforms'][arch]['config']}
            self.receipts[(arch, 'container')] = dict(common, checks=list(CHECKS))
            self.receipts[(arch, 'scan')] = dict(common, scanners=['vuln', 'secret'])
        self.calls = []
        self.existing = {}
        self.fail = None

    def tearDown(self):
        self.tmp.cleanup()

    def invoke(self, binary, *args):
        self.calls.append((str(binary), *args))
        if self.fail and (str(binary), *args[:1]) == self.fail:
            raise subprocess.CalledProcessError(1, args)
        if args[:2] == ('tag', 'ls'):
            import json
            return json.dumps(list(self.existing))
        if args[:2] == ('image', 'digest'):
            tag = args[-1].rsplit(':', 1)[-1]
            return self.existing.get(tag, self.digest)
        if str(binary) == 'cosign' and args[0] == 'verify':
            return '[]'
        return ''

    def run_publish(self, latest=True):
        with patch.object(publish, 'invoke', self.invoke):
            return publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, latest, self.signature)

    def test_sign_and_verify_before_public_tags(self):
        result = self.run_publish()
        self.assertEqual(result['tags'], ['sha-' + 'a' * 40, '1.5.1', '1.5', 'latest'])
        operations = [(c[0], c[1]) for c in self.calls if len(c) > 1]
        sign = operations.index(('cosign', 'sign'))
        verify = operations.index(('cosign', 'verify'))
        imports = [i for i, c in enumerate(self.calls) if c[1:3] == ('image', 'import')]
        copies = [i for i, c in enumerate(self.calls) if c[1:3] == ('image', 'copy')]
        self.assertEqual(len(imports), 1)
        self.assertTrue(self.calls[imports[0]][3].endswith(':sha-' + 'a' * 40))
        self.assertLess(imports[0], sign)
        self.assertLess(sign, verify)
        self.assertTrue(all(verify < i for i in copies))
        self.assertTrue(self.signature.exists())

    def test_sign_or_verify_failure_never_moves_public_tags(self):
        for action in ('sign', 'verify'):
            self.calls.clear(); self.fail = ('cosign', action)
            with self.assertRaises(subprocess.CalledProcessError):
                self.run_publish()
            self.assertFalse(any(c[1:3] == ('image', 'copy') for c in self.calls))

    def test_resume_matching_version_and_source(self):
        self.existing = {'1.5.1': self.digest, 'sha-' + 'a' * 40: self.digest}
        self.run_publish(False)
        self.assertFalse(any(c[1:3] == ('image', 'import') for c in self.calls))
        self.assertFalse(any(c[1:3] == ('image', 'copy') and c[-1].endswith(':1.5.1') for c in self.calls))
        self.assertTrue(any(c[:2] == ('cosign', 'verify') for c in self.calls))
        self.assertFalse(any(c[1:3] == ('image', 'copy') and c[-1].endswith(':latest') for c in self.calls))

    def test_refuse_mismatch_or_tampering_before_write(self):
        for tag in ('1.5.1', 'sha-' + 'a' * 40):
            self.calls.clear(); self.existing = {tag: 'sha256:' + 'c' * 64}
            with self.assertRaises(ValueError): self.run_publish()
            self.assertFalse(any(c[1:3] in (('image', 'import'), ('image', 'copy')) for c in self.calls))
        self.archive.write_bytes(b'changed'); self.calls.clear()
        with self.assertRaises(ValueError): self.run_publish()
        self.assertFalse(self.calls)

    def test_rehearsal_rejects_existing_version(self):
        check_version('1.5.1', {'1.5.0'})
        with self.assertRaises(ValueError): check_version('1.5.1', {'1.5.1'})

    def test_registry_failure_is_not_absence(self):
        with patch.object(publish, 'invoke', return_value='null'):
            with self.assertRaises(ValueError): publish.tags('regctl')

    def test_only_signature_tags_can_change_during_signing(self):
        fallback = 'sha256-' + self.digest[7:]
        for tag, allowed in ((fallback, True), (fallback + '.sig', True), ('unrelated', False)):
            with self.subTest(tag=tag):
                self.calls.clear()
                self.existing = {tag: 'sha256:' + 'c' * 64}
                def signing_changes_tag(binary, *args):
                    result = self.invoke(binary, *args)
                    if str(binary) == 'cosign' and args[0] == 'sign':
                        self.existing[tag] = 'sha256:' + 'd' * 64
                    return result
                with patch.object(publish, 'invoke', signing_changes_tag):
                    if allowed:
                        publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False, self.signature)
                    else:
                        with self.assertRaisesRegex(ValueError, 'previous tag'):
                            publish.publish('regctl', self.archive, self.audit, self.receipts, self.source, False, self.signature)


if __name__ == '__main__':
    unittest.main()
