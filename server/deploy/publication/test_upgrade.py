# SPDX-License-Identifier: Apache-2.0
import io
from contextlib import nullcontext
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

import upgrade
from upgrade import verify_active, verify_semantic_search


class UpgradeTest(unittest.TestCase):
    def test_cleanup_accepts_already_removed_containers_and_rejects_other_failures(self):
        missing = subprocess.CompletedProcess([], 1, stdout='', stderr='Error: No such container: fixture')
        ok = subprocess.CompletedProcess([], 0, stdout='', stderr='')
        with patch.object(upgrade.subprocess, 'run', side_effect=[missing, ok, ok]) as run:
            upgrade.cleanup_resources(['fixture'], 'network', True, 'image', True)
            self.assertEqual(run.call_count, 3)
        missing_image = subprocess.CompletedProcess([], 1, stdout='', stderr='Error: No such image: fixture')
        with patch.object(upgrade.subprocess, 'run', return_value=missing_image):
            upgrade.cleanup_resources([], 'network', False, 'image', True)
        with patch.object(upgrade.subprocess, 'run', return_value=missing), self.assertRaisesRegex(ValueError, 'image'):
            upgrade.cleanup_resources([], 'network', False, 'image', True)
        denied = subprocess.CompletedProcess([], 1, stdout='', stderr='permission denied')
        with patch.object(upgrade.subprocess, 'run', return_value=denied), self.assertRaisesRegex(ValueError, 'image'):
            upgrade.cleanup_resources([], 'network', False, 'image', True)
        with patch.object(upgrade.subprocess, 'run', return_value=denied), self.assertRaisesRegex(ValueError, 'container'):
            upgrade.cleanup_resources(['fixture'], 'network', False, 'image', False)
        with patch.object(upgrade.subprocess, 'run', side_effect=[OSError('docker unavailable'), ok]) as run, self.assertRaisesRegex(ValueError, 'container'):
            upgrade.cleanup_resources(['fixture'], 'network', True, 'image', False)
        self.assertEqual(run.call_count, 2)

    def test_cleanup_does_not_mask_the_original_error(self):
        denied = subprocess.CompletedProcess([], 1, stdout='', stderr='permission denied')
        with patch.object(upgrade.subprocess, 'run', return_value=denied), patch('sys.stderr', new_callable=io.StringIO) as errors:
            with self.assertRaisesRegex(RuntimeError, 'original failure'):
                try:
                    raise RuntimeError('original failure')
                finally:
                    upgrade.cleanup_resources(['fixture'], 'network', True, 'image', True)
            self.assertIn('failed to clean up', errors.getvalue())

    def test_published_port_waits_and_requires_loopback(self):
        transient = subprocess.CompletedProcess([], 1, stdout='', stderr='')
        valid = subprocess.CompletedProcess([], 0, stdout='127.0.0.1:1234\n', stderr='')
        with patch.object(upgrade.subprocess, 'run', side_effect=[transient, valid]), patch.object(upgrade.time, 'sleep'):
            self.assertEqual(upgrade.published_loopback_port('fixture'), '127.0.0.1:1234')
        public = subprocess.CompletedProcess([], 0, stdout='0.0.0.0:1234\n', stderr='')
        with patch.object(upgrade.subprocess, 'run', return_value=public), patch.object(upgrade.time, 'sleep'), self.assertRaises(ValueError):
            upgrade.published_loopback_port('fixture')

    def test_semantic_search_requires_index_fingerprint_and_vector_hit(self):
        result = {'envelope': {'index_version': 'fixture',
                               'provider_fingerprint': 'endpoint/sem-1234/768'},
                  'hits': [{'text': 'semantic upgrade fixture', 'vector_distance': 0.0}]}
        def call(_base, path, *args, **kwargs):
            return {'semantic_index_id': 'fixture'} if path.endswith('/inference') else result
        with patch.object(upgrade, 'request', side_effect=call):
            verify_semantic_search('http://fixture', 'fixture', 768)
        for changed in (
            {'envelope': {'index_version': 'other', 'provider_fingerprint': 'endpoint/sem-1234/768'}, 'hits': result['hits']},
            {'envelope': {'index_version': 'fixture', 'provider_fingerprint': 'endpoint/sem-1234/1024'}, 'hits': result['hits']},
            {'envelope': result['envelope'], 'hits': []},
            {'envelope': result['envelope'], 'hits': [{'text': 'semantic upgrade fixture'}]},
        ):
            def call_bad(_base, path, *args, **kwargs):
                return {'semantic_index_id': 'fixture'} if path.endswith('/inference') else changed
            with self.subTest(changed=changed), patch.object(upgrade, 'request', side_effect=call_bad), self.assertRaises(ValueError):
                verify_semantic_search('http://fixture', 'fixture', 768)

    def test_missing_or_unexpected_migration_fails_rehearsal(self):
        with patch.object(upgrade, 'docker', return_value='92') as docker:
            upgrade.verify_migrations('fixture-db', 92)
            self.assertIn('HAVING bool_and(success)', docker.call_args.args[-1])
        required = (100, 101, 102)
        with patch.object(upgrade, 'docker', return_value='103') as docker:
            upgrade.verify_migrations('fixture-db', 103, also_required=required)
            sql = docker.call_args.args[-1]
            self.assertIn('HAVING bool_and(success)', sql)
            for version in required:
                self.assertIn(f'AND bool_or(version = {version})', sql)
        for observed in ('', '92', '102', '104'):
            with self.subTest(observed=observed), patch.object(upgrade, 'docker', return_value=observed):
                with self.assertRaisesRegex(ValueError, 'expected successful migrations through 0103, including 0100, 0101, 0102'):
                    upgrade.verify_migrations('fixture-db', 103, also_required=required)

    def test_tls_refusal_requires_a_failed_exit_and_the_documented_message(self):
        message = ('MUNARIUM_TLS_CERT_FILE is not set. '
                   'TLS is the default for the REST and gRPC listeners')
        for status, log in [('1', message), ('0', message), ('1', 'database error')]:
            with self.subTest(status=status, log=log):
                waited = subprocess.CompletedProcess([], 0, stdout=status + '\n', stderr='')
                logs = subprocess.CompletedProcess([], 0, stdout='', stderr=log)
                with patch.object(upgrade.subprocess, 'run', side_effect=[waited, logs]) as run:
                    if status == '1' and log == message:
                        upgrade.verify_tls_refusal('fixture')
                        self.assertEqual(run.call_args_list[0].args[0], ['docker', 'wait', 'fixture'])
                        self.assertEqual(run.call_args_list[1].args[0], ['docker', 'logs', 'fixture'])
                    else:
                        with self.assertRaises(ValueError):
                            upgrade.verify_tls_refusal('fixture')

    def test_failed_upgrade_never_writes_a_success_receipt(self):
        archive = MagicMock()
        archive.__enter__.return_value.extractfile.return_value = io.BytesIO(
            json.dumps({'config': {'digest': 'sha256:' + 'd' * 64}}).encode()
        )
        with tempfile.TemporaryDirectory() as directory, \
             patch.object(upgrade.platform, 'machine', return_value='x86_64'), \
             patch.object(upgrade, 'audit_archive', return_value=('sha256:' + 'a' * 64, {'amd64': 'sha256:' + 'b' * 64})), \
             patch.object(upgrade.tarfile, 'open', return_value=archive), \
             patch.object(upgrade, 'extracted_layout', return_value=nullcontext(Path('layout'))), \
             patch.object(upgrade, 'docker', side_effect=subprocess.CalledProcessError(1, 'docker')), \
             patch.object(upgrade.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0)) as run:
            output = Path(directory) / 'upgrade.json'
            with self.assertRaises(subprocess.CalledProcessError):
                upgrade.rehearse(Path('fixture.tar'), '1.6.0', 'c' * 40, output)
            self.assertFalse(output.exists())
            self.assertTrue(any('oci:layout:candidate' in call.args[0] and any(arg.startswith('docker-archive:') for arg in call.args[0]) for call in run.call_args_list))
            self.assertTrue(any(call.args[0][:3] == ['docker', 'load', '--input'] for call in run.call_args_list))
            self.assertTrue(any(call.args[0][:3] == ['docker', 'image', 'rm'] for call in run.call_args_list))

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
