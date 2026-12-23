# SPDX-License-Identifier: Apache-2.0
"""Generate a throwaway certificate set for local Lens stacks and smoke tests.

Writes `ca.crt`, `lens.crt` and `lens.key` into an output directory with the
`openssl` command line. Keys are ECDSA P-256. The CA's private key lives in a
temporary directory and is deleted, so the set cannot be extended; generate a
new one instead. The leaf names `lens`, `localhost`, `127.0.0.1` and `::1`,
plus any `--san`. Existing files are never overwritten.

For a deployment, use certificates from the organization's authority, or the
set from Munarium Server's `munarium-server tls-init`. Never commit the output;
the repository ignores `*.crt`, `*.key` and `/tls/`.

Usage:
  python scripts/generate_tls.py --out <directory> [--san <name>]... [--days <n>]
"""
import argparse
import ipaddress
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile

NAMES = ('lens', 'localhost', '127.0.0.1', '::1')
FILES = ('ca.crt', 'lens.crt', 'lens.key')


def _openssl(*args):
    openssl = shutil.which('openssl')
    if openssl is None:
        raise RuntimeError('openssl was not found on PATH')
    subprocess.run([openssl, *args], check=True, stdin=subprocess.DEVNULL,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def _alt_name(name):
    try:
        return 'IP:' + str(ipaddress.ip_address(name))
    except ValueError:
        return 'DNS:' + name


def generate(out, sans=(), days=30):
    """Write the set into `out` and return the three paths."""
    if not 1 <= days <= 825:
        raise ValueError('days must be from 1 to 825')
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    paths = {name: out / name for name in FILES}
    existing = [name for name, path in paths.items() if path.exists()]
    if existing:
        raise FileExistsError('refusing to overwrite ' + ', '.join(existing))
    names = list(dict.fromkeys([*NAMES, *sans]))
    ec = ('-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes')
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        _openssl('req', '-x509', '-new', *ec, '-keyout', str(work / 'ca.key'),
                 '-out', str(paths['ca.crt']), '-days', str(days), '-subj', '/CN=Lens throwaway CA',
                 '-addext', 'basicConstraints=critical,CA:TRUE',
                 '-addext', 'keyUsage=critical,keyCertSign,cRLSign')
        _openssl('req', '-new', *ec, '-keyout', str(paths['lens.key']),
                 '-out', str(work / 'lens.csr'), '-subj', '/CN=lens')
        (work / 'leaf.ext').write_text(
            '[leaf]\n'
            'subjectAltName=' + ','.join(_alt_name(name) for name in names) + '\n'
            'basicConstraints=critical,CA:FALSE\n'
            'keyUsage=critical,digitalSignature\n'
            'extendedKeyUsage=serverAuth\n')
        _openssl('x509', '-req', '-in', str(work / 'lens.csr'), '-CA', str(paths['ca.crt']),
                 '-CAkey', str(work / 'ca.key'), '-set_serial', '0x' + secrets.token_hex(16),
                 '-days', str(days), '-extfile', str(work / 'leaf.ext'), '-extensions', 'leaf',
                 '-out', str(paths['lens.crt']))
    os.chmod(paths['lens.key'], 0o600)
    return paths


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--out', required=True, help='directory for ca.crt, lens.crt and lens.key')
    parser.add_argument('--san', action='append', default=[], help='another DNS name or IP address for the leaf')
    parser.add_argument('--days', type=int, default=30, help='validity in days, 1 to 825 (default 30)')
    args = parser.parse_args()
    for name, path in generate(args.out, args.san, args.days).items():
        print(name + ': ' + str(path))


if __name__ == '__main__':
    main()
