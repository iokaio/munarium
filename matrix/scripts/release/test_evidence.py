# SPDX-License-Identifier: Apache-2.0
import copy
import unittest
from evidence import CHECKS, validate


class EvidenceTests(unittest.TestCase):
    def setUp(self):
        self.audit = {'status': 'passed', 'revision': 'a' * 40, 'digest': 'sha256:' + 'b' * 64, 'archive_sha256': 'c' * 64, 'version': '1.5.0', 'platforms': {a: {'config': 'sha256:' + ('d' if a == 'amd64' else 'e') * 64} for a in ('amd64', 'arm64')}}
        self.source = {'status': 'passed', 'revision': self.audit['revision'], 'version': self.audit['version'], 'workflow_runs': [1]}
        self.receipts = {}
        for arch in ('amd64', 'arm64'):
            common = {'status': 'passed', 'revision': self.audit['revision'], 'digest': self.audit['digest'], 'architecture': arch, 'config': self.audit['platforms'][arch]['config']}
            self.receipts[(arch, 'container')] = dict(common, checks=list(CHECKS))
            self.receipts[(arch, 'scan')] = dict(common, scanners=['vuln', 'secret'])

    def test_complete(self):
        self.assertEqual(validate(self.audit, self.receipts, 'c' * 64, self.source), [])

    def test_changed_archive_or_receipts(self):
        self.assertTrue(validate(self.audit, self.receipts, 'd' * 64, self.source))
        for key, field, value in ((('amd64', 'scan'), 'digest', 'wrong'), (('arm64', 'container'), 'status', 'failed'), (('arm64', 'scan'), 'scanners', ['vuln']), (('amd64', 'container'), 'checks', [])):
            receipts = copy.deepcopy(self.receipts); receipts[key][field] = value
            self.assertTrue(validate(self.audit, receipts, 'c' * 64, self.source))

    def test_source_ci_identity_required(self):
        self.source["revision"] = "d" * 40
        self.assertTrue(validate(self.audit, self.receipts, "c" * 64, self.source))

    def test_missing_platform(self):
        del self.receipts[('arm64', 'scan')]
        self.assertTrue(validate(self.audit, self.receipts, 'c' * 64, self.source))


if __name__ == '__main__':
    unittest.main()
