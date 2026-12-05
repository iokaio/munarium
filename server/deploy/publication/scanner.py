# SPDX-License-Identifier: Apache-2.0
"""Install the reviewed Trivy binary after verifying its release archive."""
import argparse
import hashlib
import io
import os
import sys
import tarfile
import urllib.request
from pathlib import Path

VERSION = '0.69.3'
ARCHIVES = {
    'amd64': ('Linux-64bit', '1816b632dfe529869c740c0913e36bd1629cb7688bd5634f4a858c1d57c88b75'),
    'arm64': ('Linux-ARM64', '7e3924a974e912e57b4a99f65ece7931f8079584dae12eb7845024f97087bdfd'),
}


def install(arch, output):
    platform, expected = ARCHIVES[arch]
    url = f'https://github.com/aquasecurity/trivy/releases/download/v{VERSION}/trivy_{VERSION}_{platform}.tar.gz'
    request = urllib.request.Request(url, headers={'User-Agent': 'munarium-release-verifier'})
    with urllib.request.urlopen(request, timeout=120) as response:
        payload = response.read()
    if hashlib.sha256(payload).hexdigest() != expected:
        raise ValueError('scanner archive checksum mismatch')
    with tarfile.open(fileobj=io.BytesIO(payload), mode='r:gz') as archive:
        candidates = [member for member in archive.getmembers() if member.name == 'trivy']
        if len(candidates) != 1 or not candidates[0].isfile():
            raise ValueError('scanner binary missing or ambiguous')
        binary = archive.extractfile(candidates[0]).read()
    with output.open('xb') as stream:
        stream.write(binary)
    os.chmod(output, 0o755)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--arch', choices=ARCHIVES, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    try:
        install(args.arch, args.output)
    except (OSError, ValueError, tarfile.TarError) as error:
        print(f'scanner installation failed: {error}', file=sys.stderr)
        return 1
    print(f'Trivy {VERSION} checksum verified for {args.arch}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
