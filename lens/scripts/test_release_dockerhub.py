# SPDX-License-Identifier: Apache-2.0
import io
import json
import unittest
import urllib.error
from types import SimpleNamespace
import release_dockerhub as hub


class Registry:
    def __init__(self, values=None):
        self.values = dict(values or {})
    def tags(self):
        return set(self.values)
    def digest(self, tag):
        return self.values.get(tag)


class DockerHubTests(unittest.TestCase):
    version = '1.5.1'
    revision = 'a' * 40
    digest = 'sha256:' + 'b' * 64

    def test_rejects_wrong_immutable_and_newer_release(self):
        for tag in ('1.5.1', 'sha-' + self.revision, '1.6.0'):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                hub.check(Registry({tag: 'sha256:' + 'c' * 64}), self.version, self.revision, self.digest, 'cpu')

    def test_rejects_unknown_latest(self):
        with self.assertRaisesRegex(ValueError, 'latest does not match'):
            hub.check(Registry({'latest': self.digest}), self.version, self.revision, self.digest, 'cpu')

    def test_stage_signs_and_attests_before_tag_promotion(self):
        calls = []
        def execute(command, **_kwargs):
            calls.append(command)
            return SimpleNamespace(stdout=self.digest + '\n')
        hub.stage(Registry(), self.version, self.revision, self.digest, 'cpu', 'image', execute)
        self.assertEqual(calls[0][0], 'skopeo')
        self.assertTrue(calls[0][-1].endswith('@' + self.digest))
        self.assertEqual(sum(c[:2] == ['cosign', 'attest'] for c in calls), 2)
        self.assertEqual(sum(c[:2] == ['cosign', 'verify-attestation'] for c in calls), 2)
        self.assertFalse(any(c[:2] == ['crane', 'copy'] for c in calls))

    def test_promotion_and_retry_only_move_expected_tags(self):
        registry = Registry({'1.5.1': self.digest, 'sha-' + self.revision: self.digest})
        calls = []
        def execute(command, **_kwargs):
            calls.append(command)
            if command[:2] == ['crane', 'copy']:
                registry.values[command[-1].rsplit(':', 1)[1]] = self.digest
            return SimpleNamespace(stdout=self.digest + '\n')
        hub.promote(registry, self.version, self.revision, self.digest, 'cpu', execute)
        copied = [c[-1] for c in calls if c[:2] == ['crane', 'copy']]
        self.assertEqual(copied, [hub.DESTINATION + ':1.5', hub.DESTINATION + ':latest'])

    def test_failed_signature_never_publishes_image_tags(self):
        calls = []
        def execute(command, **_kwargs):
            calls.append(command)
            if command[:2] == ['cosign', 'sign']:
                raise RuntimeError('signature failed')
            return SimpleNamespace(stdout=self.digest + '\n')
        with self.assertRaisesRegex(RuntimeError, 'signature failed'):
            hub.stage(Registry(), self.version, self.revision, self.digest, 'cuda', 'image', execute)
        self.assertFalse(any(c[:2] == ['crane', 'copy'] for c in calls))

    def test_digest_drift_stops_before_signing(self):
        calls = []
        def execute(command, **_kwargs):
            calls.append(command)
            return SimpleNamespace(stdout='sha256:' + 'd' * 64 + '\n')
        with self.assertRaisesRegex(ValueError, 'staged image digest'):
            hub.stage(Registry(), self.version, self.revision, self.digest, 'cpu', 'image', execute)
        self.assertFalse(any(c[:2] == ['cosign', 'sign'] for c in calls))

    def test_public_listing_and_registry_digest_use_fixed_hosts(self):
        requests = []
        class Response(io.BytesIO):
            def __init__(self, body, headers=None):
                super().__init__(json.dumps(body).encode())
                self.headers = headers or {}
        def open_url(request, timeout):
            requests.append(request)
            if request.full_url.startswith(hub.HUB):
                return Response({'results': [{'name': '1.5.1'}], 'next': None})
            if request.full_url == hub.AUTH:
                return Response({'token': 'synthetic'})
            return Response({}, {'Docker-Content-Digest': self.digest})
        registry = hub.Hub(open_url)
        self.assertEqual(registry.tags(), {'1.5.1'})
        self.assertEqual(registry.digest('1.5.1'), self.digest)
        self.assertTrue(requests[-1].full_url.startswith(hub.REGISTRY))
        self.assertNotIn('synthetic', requests[-1].full_url)

    def test_expired_pull_token_is_refreshed_and_other_errors_fail(self):
        calls = []
        class Response(io.BytesIO):
            def __init__(self, body, headers=None):
                super().__init__(json.dumps(body).encode())
                self.headers = headers or {}
        def open_url(request, timeout):
            calls.append(request.full_url)
            if request.full_url == hub.AUTH:
                return Response({'token': 'synthetic'})
            if calls.count(request.full_url) == 1:
                raise urllib.error.HTTPError(request.full_url, 401, 'expired', {}, None)
            return Response({}, {'Docker-Content-Digest': self.digest})
        self.assertEqual(hub.Hub(open_url).digest('latest'), self.digest)
        self.assertEqual(calls.count(hub.AUTH), 2)
        def forbidden(request, timeout):
            if request.full_url == hub.AUTH:
                return Response({'token': 'synthetic'})
            raise urllib.error.HTTPError(request.full_url, 403, 'forbidden', {}, None)
        with self.assertRaises(urllib.error.HTTPError):
            hub.Hub(forbidden).digest('latest')


if __name__ == '__main__':
    unittest.main()
