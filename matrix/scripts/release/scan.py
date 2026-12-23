# SPDX-License-Identifier: Apache-2.0
"""Run a checksum-pinned vulnerability and secret scanner on an audited image."""
import argparse
import hashlib
import io
import json
import os
import subprocess
import tarfile
import tempfile
import urllib.request
from pathlib import Path

RELEASE = '0.74.0'
PACKAGES = {
    'amd64': ('trivy_0.74.0_Linux-64bit.tar.gz', '2ae6fe3ee734b7fdf11335663e18c75ea12dccc76062f09f164a3b0f8be4371a'),
    'arm64': ('trivy_0.74.0_Linux-ARM64.tar.gz', 'b94ce1976bbf3c15b514b605ee88be7c6d94a29be2302847ff01cb794d47aad5'),
}


def scanner_binary(archive, expected):
    if hashlib.sha256(archive).hexdigest() != expected:
        raise ValueError('scanner checksum mismatch')
    with tarfile.open(fileobj=io.BytesIO(archive), mode='r:gz') as source:
        matches = [m for m in source.getmembers() if m.name == 'trivy' and m.isfile()]
        if len(matches) != 1:
            raise ValueError('scanner archive lacks one executable')
        return source.extractfile(matches[0]).read()


def scan(arch, audit_dir, output):
    output.unlink(missing_ok=True)
    audit = json.loads((audit_dir / 'audit.json').read_text(encoding='utf-8'))
    if audit['status'] != 'passed' or arch not in audit['platforms']:
        raise ValueError('passing image audit required')
    package, checksum = PACKAGES[arch]
    url = f'https://github.com/aquasecurity/trivy/releases/download/v{RELEASE}/{package}'
    with urllib.request.urlopen(url, timeout=120) as response:
        binary = scanner_binary(response.read(), checksum)
    with tempfile.TemporaryDirectory(prefix='matrix-scanner-') as directory:
        executable = Path(directory) / 'trivy'
        executable.write_bytes(binary); os.chmod(executable, 0o700)
        subprocess.run([str(executable), 'image', '--input', str(audit_dir / f'{arch}.docker.tar'),
                        '--scanners', 'vuln,secret', '--severity', 'HIGH,CRITICAL',
                        '--exit-code', '1', '--timeout', '20m', '--format', 'json',
                        '--output', str(Path(directory) / 'scan.json')], check=True)
    receipt = {'status': 'passed', 'revision': audit['revision'], 'digest': audit['digest'],
               'architecture': arch, 'config': audit['platforms'][arch]['config'],
               'scanner': 'trivy ' + RELEASE, 'scanners': ['vuln', 'secret']}
    output.write_text(json.dumps(receipt, indent=2) + '\n', encoding='utf-8')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('architecture', choices=PACKAGES)
    parser.add_argument('audit_directory', type=Path)
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    scan(args.architecture, args.audit_directory, args.output)
