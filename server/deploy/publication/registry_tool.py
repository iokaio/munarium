# SPDX-License-Identifier: Apache-2.0
"""Install the reviewed registry tool with a fixed binary checksum."""
import argparse
import hashlib
import os
import sys
import urllib.request
from pathlib import Path

VERSION = 'v0.11.6'
CHECKSUMS = {
    'amd64': '8e0e62a497fcdb8048d18aa927a139613176ba0531f412bc541044e28f9856bd',
    'arm64': 'a9b71a3ee79b2d1dbbd7d51fd5e8fa214722c192864235d3d8764463c751a1ff',
}


def install(arch, output):
    url = f'https://github.com/regclient/regclient/releases/download/{VERSION}/regctl-linux-{arch}'
    req = urllib.request.Request(url, headers={'User-Agent': 'munarium-release-verifier'})
    with urllib.request.urlopen(req, timeout=120) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != CHECKSUMS[arch]:
        raise ValueError('registry tool checksum mismatch')
    with output.open('xb') as stream:
        stream.write(data)
    os.chmod(output, 0o755)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--arch', required=True, choices=CHECKSUMS)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    try:
        install(args.arch, args.output)
    except (ValueError, OSError) as error:
        print(f'registry tool installation failed: {error}', file=sys.stderr)
        return 1
    print(f'regctl {VERSION} checksum verified')
    return 0


if __name__ == '__main__':
    sys.exit(main())
