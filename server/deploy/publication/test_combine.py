# SPDX-License-Identifier: Apache-2.0
import copy
import unittest

from combine import combine
from test_evidence import EvidenceTest


class CombineTest(EvidenceTest):
    def test_combines_only_matching_receipts(self):
        d = self.doc
        combined = combine(self.archive, '1.6.0', self.revision, d['source_ci'], d['platforms']['amd64'], d['platforms']['arm64'], d['upgrade'])
        self.assertEqual(combined['index_digest'], self.digest)
        bad = copy.deepcopy(d['platforms']['arm64'])
        bad['revision'] = '0' * 40
        with self.assertRaises(ValueError):
            combine(self.archive, '1.6.0', self.revision, d['source_ci'], d['platforms']['amd64'], bad, d['upgrade'])


if __name__ == '__main__':
    unittest.main()
