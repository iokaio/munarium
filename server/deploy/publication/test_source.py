# SPDX-License-Identifier: Apache-2.0
import io
import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import unittest
from unittest.mock import patch
from pathlib import Path

import source

from source import REQUIRED, validate_checks


class SourceTest(unittest.TestCase):
    def setUp(self):
        self.revision = 'a' * 40
        self.runs = [{'name': name, 'head_sha': self.revision, 'id': i + 1,
                      'app': {'slug': 'github-actions'}, 'check_suite': {'head_branch': 'main'},
                      'status': 'completed', 'conclusion': 'success', 'html_url': 'https://example.invalid/check'}
                     for i, name in enumerate(REQUIRED)]

    def test_green(self):
        self.assertEqual(len(validate_checks(self.runs, self.revision)), len(REQUIRED))

    def test_required_names_match_ci_job_names(self):
        # GitHub names a matrix job "<job> (<value>)". The clients conformance
        # job runs once per listener, so the release must require both runs.
        root = Path(__file__).resolve().parents[3]
        workflows = ''.join(p.read_text(encoding='utf-8')
                            for p in (root / '.github' / 'workflows').glob('*.yml'))
        self.assertIn('listener: [tls, plaintext]', workflows)
        self.assertIn('conformance (plaintext)', REQUIRED)
        self.assertIn('conformance (tls)', REQUIRED)
        self.assertNotIn('conformance', REQUIRED)
        runs = [run for run in self.runs if run['name'] != 'conformance (tls)']
        with self.assertRaises(ValueError):
            validate_checks(runs, self.revision)

    def test_missing_wrong_revision_and_later_failure(self):
        with self.assertRaises(ValueError):
            validate_checks(self.runs[:-1], self.revision)
        with self.assertRaises(ValueError):
            validate_checks(self.runs, 'b' * 40)
        later = dict(self.runs[0], id=999, conclusion='failure')
        with self.assertRaises(ValueError):
            validate_checks(self.runs + [later], self.revision)

    def test_github_token_header_and_anonymous_access(self):
        for token in (None, 'fixture-token-value'):
            def response(request, timeout):
                self.assertEqual(request.get_header('Authorization'), 'Bearer ' + token if token else None)
                return io.BytesIO(json.dumps({'check_runs': []}).encode())
            environment = {'GITHUB_TOKEN': token} if token else {}
            with self.subTest(authenticated=bool(token)), patch.dict(os.environ, environment, clear=True), \
                 patch.object(source.urllib.request, 'urlopen', side_effect=response), \
                 patch.object(source, 'validate_checks', return_value=[]):
                self.assertEqual(source.get_checks(self.revision), [])

    def test_rate_limit_errors_do_not_disclose_token(self):
        for status in (403, 429):
            for token in (None, 'fixture-token-value'):
                error = urllib.error.HTTPError('https://example.invalid', status, 'fixture-token-value', {}, None)
                environment = {'GITHUB_TOKEN': token} if token else {}
                with self.subTest(status=status, authenticated=bool(token)), patch.dict(os.environ, environment, clear=True), \
                     patch.object(source.urllib.request, 'urlopen', side_effect=error), self.assertRaises(ValueError) as caught:
                    source.get_checks(self.revision)
                self.assertIn(str(status), str(caught.exception))
                self.assertIn('authenticated' if token else 'anonymous', str(caught.exception))
                self.assertNotIn('fixture-token-value', str(caught.exception))

    def test_token_not_written_to_evidence_or_output(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / 'checks.json'
            args = ['source.py', '--version', '1.6.0', '--revision', self.revision, '--output', str(output)]
            manifest = '[workspace.package]\nversion = "1.6.0"\n'
            result = subprocess.CompletedProcess([], 0, stdout=manifest)
            with patch.dict(os.environ, {'GITHUB_TOKEN': 'fixture-token-value'}, clear=True), \
                 patch.object(sys, 'argv', args), patch.object(source, 'tag_on_main'), \
                 patch.object(source.subprocess, 'run', return_value=result), \
                 patch.object(source, 'get_checks', return_value=[]), \
                 patch('sys.stdout', new_callable=io.StringIO) as stdout, \
                 patch('sys.stderr', new_callable=io.StringIO) as stderr:
                self.assertEqual(source.main(), 0)
            self.assertNotIn('fixture-token-value', output.read_text(encoding='utf-8'))
            self.assertNotIn('fixture-token-value', stdout.getvalue() + stderr.getvalue())

    def test_previous_release_is_no_longer_the_reviewed_target(self):
        args = ['source.py', '--version', '1.5.3', '--revision', self.revision,
                '--output', 'unused.json']
        with patch.object(sys, 'argv', args), patch.object(source, 'tag_on_main') as tag, \
             patch('sys.stderr', new_callable=io.StringIO) as stderr:
            self.assertEqual(source.main(), 1)
        tag.assert_not_called()
        self.assertIn('version is not the reviewed first target', stderr.getvalue())

    def test_transport_error_does_not_disclose_token(self):
        with patch.dict(os.environ, {'GITHUB_TOKEN': 'fixture-token-value'}, clear=True), \
             patch.object(source.urllib.request, 'urlopen', side_effect=OSError('fixture-token-value')), \
             self.assertRaises(ValueError) as caught:
            source.get_checks(self.revision)
        self.assertNotIn('fixture-token-value', str(caught.exception))
        self.assertIn('authenticated', str(caught.exception))

    def test_untrusted_app_or_non_main_not_accepted(self):
        for field, value in [('app', {'slug': 'other'}), ('check_suite', {'head_branch': 'branch'})]:
            altered = [dict(run) for run in self.runs]
            altered[0][field] = value
            with self.assertRaises(ValueError):
                validate_checks(altered, self.revision)


if __name__ == '__main__':
    unittest.main()
