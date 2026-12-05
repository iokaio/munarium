# SPDX-License-Identifier: Apache-2.0
import unittest

from upgrade import verify_active


class UpgradeTest(unittest.TestCase):
    def test_restored_authority_requires_all_receipts(self):
        def call(path, body=None, **kwargs):
            if '/findings' in path:
                return {'findings': [{'finding': {'rule_id': 'governance.policy-revision'}}]}
            if path == '/v1/source-retention':
                return {'records': [{'path': 'fictional/held.txt', 'hold': True, 'denied': True}]}
            if path.startswith('/v1/sources/'):
                return {'type': 'urn:test:source-denied'}
            if kwargs.get('key') == 'failure':
                return {'type': 'urn:test:command-unresolved'}
            return {'version_id': 'same'}
        verify_active(call, 'profile', {'version_id': 'same'}, 'source')
        with self.assertRaises(ValueError):
            verify_active(call, 'profile', {'version_id': 'different'}, 'source')
        with self.assertRaises(ValueError):
            verify_active(lambda *args, **kwargs: {}, 'profile', {}, 'source')


if __name__ == '__main__':
    unittest.main()
