# SPDX-License-Identifier: Apache-2.0
import contextlib
import io
import subprocess
import unittest
from unittest.mock import Mock, patch

import verify_signature


def failure(stderr, code=10):
    return subprocess.CalledProcessError(code, ['cosign', 'verify'], output='signature payload', stderr=stderr)


class VerifySignatureTests(unittest.TestCase):
    def test_not_found_then_success(self):
        run = Mock(side_effect=[failure('Error: no signatures found\n2026/12/05 10:11:12 error during command execution: no signatures found\n'), 'verified'])
        with patch.object(verify_signature.time, 'sleep') as sleep:
            self.assertEqual(verify_signature.verify('image@sha256:test', run), 'verified')
        self.assertEqual(run.call_count, 2)
        sleep.assert_called_once_with(5)
        self.assertIn(verify_signature.IDENTITY, run.call_args.args)
        self.assertIn(verify_signature.ISSUER, run.call_args.args)

    def test_persistent_not_found_surfaces_stderr_and_never_stdout(self):
        run = Mock(side_effect=lambda *args: (_ for _ in ()).throw(failure('Error: no signatures found\n')))
        stderr = io.StringIO()
        with patch.object(verify_signature.time, 'sleep') as sleep, contextlib.redirect_stderr(stderr):
            with self.assertRaises(subprocess.CalledProcessError):
                verify_signature.verify('image@sha256:test', run)
        self.assertEqual(run.call_count, 7)
        self.assertEqual(sum(call.args[0] for call in sleep.call_args_list), 120)
        self.assertIn('Error: no signatures found', stderr.getvalue())
        self.assertNotIn('signature payload', stderr.getvalue())

    def test_identity_and_other_failures_are_not_retried(self):
        for message, code in [('Error: no matching signatures: identity mismatch', 10),
                              ('Error: no signatures found\nidentity mismatch', 10),
                              ('Error: no signatures found', 1), ('registry unavailable', 10)]:
            with self.subTest(message=message, code=code):
                run = Mock(side_effect=failure(message, code))
                stderr = io.StringIO()
                with patch.object(verify_signature.time, 'sleep') as sleep, contextlib.redirect_stderr(stderr):
                    with self.assertRaises(subprocess.CalledProcessError):
                        verify_signature.verify('image@sha256:test', run)
                self.assertEqual(run.call_count, 1)
                sleep.assert_not_called()
                self.assertIn(message, stderr.getvalue())


if __name__ == '__main__':
    unittest.main()
