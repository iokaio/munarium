# SPDX-License-Identifier: Apache-2.0
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from generate_tls import generate


@unittest.skipIf(shutil.which('openssl') is None, 'openssl is not on PATH')
class GenerateTlsTest(unittest.TestCase):
    def test_leaf_chains_to_the_ca_and_names_the_service(self):
        with tempfile.TemporaryDirectory() as name:
            paths = generate(Path(name) / 'tls', sans=['lens.internal'], days=2)
            self.assertEqual(sorted(paths), ['ca.crt', 'lens.crt', 'lens.key'])
            self.assertEqual(sorted(p.name for p in (Path(name) / 'tls').iterdir()),
                             ['ca.crt', 'lens.crt', 'lens.key'])
            for host in ['lens', 'localhost', 'lens.internal']:
                subprocess.run(['openssl', 'verify', '-CAfile', str(paths['ca.crt']),
                                '-verify_hostname', host, '-purpose', 'sslserver',
                                str(paths['lens.crt'])], check=True, capture_output=True)
            subprocess.run(['openssl', 'verify', '-CAfile', str(paths['ca.crt']),
                            '-verify_ip', '127.0.0.1', str(paths['lens.crt'])],
                           check=True, capture_output=True)
            wrong = subprocess.run(['openssl', 'verify', '-CAfile', str(paths['ca.crt']),
                                    '-verify_hostname', 'other.invalid', str(paths['lens.crt'])],
                                   capture_output=True)
            self.assertNotEqual(wrong.returncode, 0)
            self.assertIn(b'PRIVATE KEY', paths['lens.key'].read_bytes())

    def test_refuses_to_overwrite(self):
        with tempfile.TemporaryDirectory() as name:
            (Path(name) / 'lens.key').write_text('existing')
            with self.assertRaises(FileExistsError):
                generate(name)
            self.assertEqual((Path(name) / 'lens.key').read_text(), 'existing')

    def test_rejects_an_out_of_range_validity(self):
        with tempfile.TemporaryDirectory() as name:
            with self.assertRaises(ValueError):
                generate(name, days=0)


if __name__ == '__main__':
    unittest.main()
