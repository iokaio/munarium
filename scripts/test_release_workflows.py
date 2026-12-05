# SPDX-License-Identifier: Apache-2.0
import tempfile
import unittest
from pathlib import Path

from check_release_workflows import inspect

BASE = """name: release
on:
  workflow_dispatch:
    inputs:
      publish:
        type: boolean
        default: false
permissions: {}
jobs:
  publish:
    if: ${{ inputs.publish == true && github.ref == 'refs/heads/main' }}
    permissions:
      contents: read
      id-token: write
    environment: release
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
"""


class ReleaseWorkflowTest(unittest.TestCase):
    def check(self, text):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'server-release.yml'
            path.write_text(text, encoding='utf-8')
            inspect(path)

    def test_valid(self):
        self.check(BASE)

    def test_rejects_unsafe_changes(self):
        for before, after in [
            ('  workflow_dispatch:', '  pull_request:'),
            ('  workflow_dispatch:', '  workflow_dispatch:\non:\n  pull_request:'),
            ('  workflow_dispatch:', '  workflow_dispatch:\n  workflow_run:'),
            ('permissions: {}', 'permissions: write-all'),
            ('default: false', 'default: true'),
            ('      id-token: write', '      id-token: write\n      packages: write'),
            ('      - uses:', '      - run: echo ${{ inputs.version }}\n      - uses:'),
            ('@3d3c42e5aac5ba805825da76410c181273ba90b1', '@v7'),
            ("inputs.publish == true && github.ref == 'refs/heads/main'", 'true'),
            ("inputs.publish == true && github.ref == 'refs/heads/main'", "inputs.publish == true || github.ref == 'refs/heads/main'"),
        ]:
            with self.subTest(before=before, after=after), self.assertRaises(ValueError):
                self.check(BASE.replace(before, after))

    def test_environment_without_oidc_still_needs_guard(self):
        with self.assertRaises(ValueError):
            self.check(BASE.replace('      id-token: write\n', '').replace('    if: ${{ inputs.publish == true && github.ref == \'refs/heads/main\' }}\n', ''))


if __name__ == '__main__':
    unittest.main()
