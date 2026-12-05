# SPDX-License-Identifier: Apache-2.0
import io
from contextlib import nullcontext
import json
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
from pathlib import Path

import certify


class CertificationTest(unittest.TestCase):
    def test_native_platform_selection(self):
        self.assertEqual(certify.native_arch('x86_64'), 'amd64')
        self.assertEqual(certify.native_arch('aarch64'), 'arm64')
        with self.assertRaises(ValueError):
            certify.native_arch('unknown')

    def test_receipt_is_written_only_after_checks_and_cleanup_runs_on_failure(self):
        revision = 'a' * 40
        digest = 'sha256:' + 'b' * 64
        manifest = 'sha256:' + 'c' * 64
        config = 'sha256:' + 'd' * 64
        archive = MagicMock()
        archive.__enter__.return_value.extractfile.side_effect = lambda name: io.BytesIO(
            json.dumps({'config': {'digest': config}}).encode()
        )
        commands = []
        fail_secret = False
        fail_cleanup = False

        def run(*args, **kwargs):
            commands.append(args)
            if fail_cleanup and 'down' in args:
                raise subprocess.CalledProcessError(1, args)
            if fail_secret and '--scanners' in args and 'secret' in args:
                raise subprocess.CalledProcessError(1, args)
            if args[:4] == ('docker', 'image', 'inspect', '--format'):
                return subprocess.CompletedProcess(args, 0, stdout=config + '\n')
            if 'ps' in args and '-q' in args:
                return subprocess.CompletedProcess(args, 0, stdout='owned-container\n')
            return subprocess.CompletedProcess(args, 0, stdout='')

        with tempfile.TemporaryDirectory() as directory, \
             patch.object(certify.platform, 'machine', return_value='x86_64'), \
             patch.object(certify, 'audit_archive', return_value=(digest, {'amd64': manifest})), \
             patch.object(certify.scanner, 'install'), \
             patch.object(certify.tarfile, 'open', return_value=archive), \
             patch.object(certify, 'extracted_layout', return_value=nullcontext(Path('layout'))), \
             patch.object(certify, 'run', side_effect=run), \
             patch.object(certify, 'check_unauthenticated'), \
             patch.object(certify, 'wait_http', return_value=b'{"version":"1.5.1"}'), \
             patch.object(certify.subprocess, 'run', side_effect=lambda args, **kwargs: subprocess.CompletedProcess(args, 2 if 'exec' in args else 0, stdout='Usage: mmctl', stderr='')):
            output = Path(directory) / 'receipt.json'
            certify.certify(Path('fixture.tar'), 'amd64', '1.5.1', revision, output)
            self.assertTrue(any('oci:layout:candidate' in command for command in commands))
            receipt = json.loads(output.read_text(encoding='utf-8'))
            self.assertEqual(receipt['stage'], 'local')
            with self.assertRaises(ValueError):
                certify.certify(Path('fixture.tar'), 'amd64', '1.5.1', revision, output)
            self.assertEqual(receipt['architecture'], 'amd64')
            self.assertEqual(set(receipt['checks']), certify.PLATFORM_CHECKS)
            self.assertTrue(any('down' in command for command in commands))
            commands.clear()
            fail_secret = True
            failed_output = Path(directory) / 'failed.json'
            with self.assertRaises(subprocess.CalledProcessError):
                certify.certify(Path('fixture.tar'), 'amd64', '1.5.1', revision, failed_output)
            self.assertFalse(failed_output.exists())
            self.assertTrue(any('down' in command for command in commands))
            fail_secret = False
            fail_cleanup = True
            cleanup_output = Path(directory) / 'cleanup-failed.json'
            with self.assertRaises(subprocess.CalledProcessError):
                certify.certify(Path('fixture.tar'), 'amd64', '1.5.1', revision, cleanup_output)
            self.assertFalse(cleanup_output.exists())

    def test_cross_architecture_fails_before_running_commands(self):
        with patch.object(certify.platform, 'machine', return_value='x86_64'), patch.object(certify, 'run') as run:
            with self.assertRaises(ValueError):
                certify.certify(Path('unused'), 'arm64', '1.5.1', 'a' * 40, Path('out'))
            run.assert_not_called()


if __name__ == '__main__':
    unittest.main()
