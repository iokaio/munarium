# SPDX-License-Identifier: Apache-2.0
import unittest

from registry import IMAGE, check_pulled, check_targets, promote, publish, tag_signed
from evidence import PLATFORM_CHECKS


class FakeRegistry:
    image = IMAGE

    def __init__(self):
        self.digest_value = 'sha256:' + 'a' * 64
        self.entries = {'1.4.0': 'sha256:' + 'b' * 64, '1.4': 'sha256:' + 'c' * 64, '1.5': 'sha256:' + 'd' * 64}
        self.calls = []

    def tags(self):
        return set(self.entries)

    def digest(self, reference):
        return self.entries[reference.rsplit(':', 1)[1]]

    def copy(self, source, tag):
        self.calls.append(('copy', tag))
        self.entries[tag] = self.digest_value

    def run(self, *args):
        self.calls.append(args)
        if args[:2] == ('image', 'import'):
            self.entries[args[2].rsplit(':', 1)[1]] = self.digest_value


class RegistryTest(unittest.TestCase):
    def test_promotion_preserves_numeric_tags(self):
        fake = FakeRegistry()
        fake.entries['1.5.1-rc.1'] = fake.digest_value
        fake.entries['sha-' + 'a' * 40] = fake.digest_value
        before = promote(fake, '1.5.1', 'a' * 40, '1', fake.digest_value)
        self.assertEqual(before['1.4.0'], 'sha256:' + 'b' * 64)
        self.assertEqual(fake.entries['1.4'], 'sha256:' + 'c' * 64)
        self.assertEqual(fake.entries['1.5'], fake.digest_value)
        promote(fake, '1.5.1', 'a' * 40, '1', fake.digest_value)
        newer = FakeRegistry()
        newer.entries.update({'1.5.1-rc.1': newer.digest_value, 'sha-' + 'a' * 40: newer.digest_value, '1.6.0': newer.digest_value})
        with self.assertRaises(ValueError):
            promote(newer, '1.5.1', 'a' * 40, '1', newer.digest_value)
        self.assertEqual(newer.calls, [])

    def test_changed_old_tag_fails_and_pulled_receipts_are_required(self):
        class ChangingRegistry(FakeRegistry):
            def copy(self, source, tag):
                super().copy(source, tag)
                self.entries['1.4.0'] = self.digest_value
        fake = ChangingRegistry()
        fake.entries.update({'1.5.1-rc.1': fake.digest_value, 'sha-' + 'a' * 40: fake.digest_value})
        with self.assertRaises(ValueError):
            promote(fake, '1.5.1', 'a' * 40, '1', fake.digest_value)
        identity = {'revision': 'a' * 40, 'index_digest': fake.digest_value, 'manifest_digest': 'sha256:' + 'f' * 64, 'architecture': 'amd64', 'stage': 'pulled', 'checks': dict.fromkeys(PLATFORM_CHECKS, True)}
        evidence = {'revision': identity['revision'], 'index_digest': identity['index_digest'], 'platforms': {'amd64': {'manifest_digest': identity['manifest_digest']}, 'arm64': {'manifest_digest': identity['manifest_digest']}}}
        arm = dict(identity, architecture='arm64')
        check_pulled({'amd64': identity, 'arm64': arm}, evidence)
        with self.assertRaises(ValueError):
            check_pulled({'amd64': identity}, evidence)
        wrong = dict(arm, index_digest='sha256:' + '0' * 64)
        with self.assertRaises(ValueError):
            check_pulled({'amd64': identity, 'arm64': wrong}, evidence)
        with self.assertRaises(ValueError):
            check_pulled({'amd64': identity, 'arm64': dict(arm, stage='local')}, evidence)

    def test_candidate_resume_and_signed_source_tag(self):
        fake = FakeRegistry()
        revision = 'a' * 40
        publish(fake, 'fixture.tar', '1.5.1', revision, '1', fake.digest_value)
        self.assertNotIn('sha-' + revision, fake.entries)
        publish(fake, 'fixture.tar', '1.5.1', revision, '1', fake.digest_value)
        self.assertEqual(sum(call[:2] == ('image', 'import') for call in fake.calls), 1)
        tag_signed(fake, '1.5.1', revision, '1', fake.digest_value)
        tag_signed(fake, '1.5.1', revision, '1', fake.digest_value)
        self.assertEqual(fake.calls.count(('copy', 'sha-' + revision)), 1)
        for tag in ('1.5.1-rc.1', 'sha-' + revision, '1.5.1'):
            bad = FakeRegistry()
            bad.entries[tag] = 'sha256:' + 'f' * 64
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                publish(bad, 'fixture.tar', '1.5.1', revision, '1', bad.digest_value)
            self.assertEqual(bad.calls, [])

    def test_plan_refuses_collisions_and_newer_release(self):
        revision = 'a' * 40
        for tag in ('1.5.1', '1.5.1-rc.1', 'sha-' + revision):
            fake = FakeRegistry()
            fake.entries[tag] = fake.digest_value
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                check_targets(fake, '1.5.1', revision, '1')
            check_targets(fake, '1.5.1', revision, '1', fake.digest_value, True)
            with self.assertRaises(ValueError):
                check_targets(fake, '1.5.1', revision, '1', 'sha256:' + 'f' * 64, True)
        fake = FakeRegistry()
        fake.entries['1.6.0'] = fake.digest_value
        with self.assertRaises(ValueError):
            check_targets(fake, '1.5.1', revision, '1', publish_run=True)

    def test_promotion_resumes_each_partial_state(self):
        revision = 'a' * 40
        for state in ((), ('1.5.1',), ('1.5.1', '1.5'), ('1.5.1', '1.5', 'latest')):
            fake = FakeRegistry()
            fake.entries.update({'1.5.1-rc.1': fake.digest_value, 'sha-' + revision: fake.digest_value})
            fake.entries.update(dict.fromkeys(state, fake.digest_value))
            before = promote(fake, '1.5.1', revision, '1', fake.digest_value)
            self.assertNotIn('1.5.1', before)
            self.assertTrue(all(fake.entries[tag] == fake.digest_value for tag in ('1.5.1', '1.5', 'latest')))
        fake.entries['1.5.1'] = 'sha256:' + 'e' * 64
        with self.assertRaises(ValueError):
            promote(fake, '1.5.1', revision, '1', fake.digest_value)


if __name__ == '__main__':
    unittest.main()
