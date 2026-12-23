# SPDX-License-Identifier: Apache-2.0
import unittest

from release_workflows import check


BASE = '''
on:
  workflow_dispatch:
permissions: {}
jobs:
  publish:
    if: inputs.publish
    environment: release
    permissions:
      id-token: write
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@0123456789abcdef0123456789abcdef01234567
'''


class ReleaseWorkflowTests(unittest.TestCase):
    def test_valid(self):
        self.assertEqual(check(BASE, True), [])

    def test_trigger(self):
        for trigger in ('pull_request', 'pull_request_target', 'workflow_run', 'issue_comment', 'push'):
            self.assertTrue(check(BASE.replace('  workflow_dispatch:', f'  {trigger}:'), True))

    def test_privileged_condition(self):
        for condition in ('true', 'inputs.publish || true', 'inputs.publish == false'):
            self.assertTrue(check(BASE.replace('if: inputs.publish', f'if: {condition}'), True))
        self.assertTrue(check(BASE.replace('    if: inputs.publish\n', ''), True))
        self.assertTrue(check(BASE.replace('    environment: release\n', '').replace('    if: inputs.publish\n', ''), True))

    def test_write_all_and_release_identification(self):
        unsafe = BASE.replace("    if: inputs.publish\n", "").replace("    environment: release\n", "").replace("    permissions:\n      id-token: write", "    permissions: write-all")
        self.assertTrue(check(unsafe, True))
        dispatch = unsafe.replace("  workflow_dispatch:", "  workflow_dispatch:\n    inputs:\n      publish:\n        type: boolean")
        self.assertTrue(check(dispatch, False))

    def test_privileged_jobs_require_both_gates(self):
        self.assertTrue(check(BASE.replace('    environment: release\n', ''), True))
        write = BASE.replace('      id-token: write', '      contents: write').replace('    if: inputs.publish\n', '')
        self.assertTrue(check(write, True))
        secret = BASE.replace('    if: inputs.publish\n', '').replace('      id-token: write', '      contents: read').replace('    runs-on:', '    env:\n      TOKEN: ${{ secrets.EXAMPLE }}\n    runs-on:')
        self.assertTrue(check(secret, True))
        self.assertTrue(check(BASE.replace('    environment: release', '    environment: other'), True))

    def test_conjunctive_publish_gate(self):
        stronger = BASE.replace('if: inputs.publish', "if: inputs.publish && github.ref == 'refs/heads/main'")
        self.assertEqual(check(stronger, True), [])
        for bad in ("inputs.publish && true || true", "inputs.publish == false", "!inputs.publish", "true && inputs.publish"):
            self.assertTrue(check(BASE.replace('if: inputs.publish', 'if: ' + bad), True))

    def test_dockerhub_token_requires_protected_publish_job(self):
        token = BASE.replace('      id-token: write', '      contents: read').replace(
            '    runs-on:', '    env:\n      TOKEN: ${{ secrets.DOCKERHUB_TOKEN }}\n    runs-on:')
        self.assertEqual(check(token, True), [])
        self.assertTrue(check(token.replace('    environment: release\n', ''), True))
        self.assertTrue(check(token.replace('    if: inputs.publish\n', ''), True))
        self.assertTrue(check(token.replace('    environment: release\n', ''), False))
        self.assertTrue(check(token.replace('    if: inputs.publish\n', ''), False))

    def test_pulled_image_uses_shared_verifier(self):
        job = BASE + '''
  verify-pulled:
    runs-on: ubuntu-24.04
    steps:
      - run: python3 scripts/release/verify_signature.py "$IMAGE" signature.json
'''
        self.assertEqual(check(job, True), [])
        self.assertTrue(check(job.replace('python3 scripts/release/verify_signature.py', 'cosign verify'), True))
        self.assertTrue(check(job.replace('python3 scripts/release/verify_signature.py', 'echo'), True))

    def test_unpinned_and_duplicate(self):
        self.assertTrue(check(BASE.replace('0123456789abcdef0123456789abcdef01234567', 'v4'), True))
        with self.assertRaises(ValueError):
            check(BASE.replace('permissions: {}', 'permissions: {}\npermissions: {}'), True)


if __name__ == '__main__':
    unittest.main()
