# SPDX-License-Identifier: Apache-2.0
"""Verify the release signature, allowing for delayed registry referrers."""
import argparse
import re
import subprocess
import sys
import time
from pathlib import Path

IDENTITY = 'https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main'
ISSUER = 'https://token.actions.githubusercontent.com'
DELAYS = (5, 10, 15, 20, 30, 40)  # 120 seconds, plus the time taken by cosign.
NOT_FOUND = re.compile(r'^(?:Error: no signatures found|(?:\d{4}/\d\d/\d\d \d\d:\d\d:\d\d )?error during command execution: no signatures found)$')


def invoke(binary, *args):
    return subprocess.run([binary, *args], check=True, capture_output=True, text=True).stdout.strip()


def verify(image, runner=None):
    runner = runner or invoke
    for attempt in range(len(DELAYS) + 1):
        try:
            return runner('cosign', 'verify', '--certificate-identity', IDENTITY,
                          '--certificate-oidc-issuer', ISSUER, image)
        except subprocess.CalledProcessError as error:
            lines = [line.strip() for line in (error.stderr or '').splitlines() if line.strip()]
            missing = error.returncode == 10 and bool(lines) and all(NOT_FOUND.fullmatch(line) for line in lines)
            if not missing or attempt == len(DELAYS):
                if error.stderr:
                    print(error.stderr.rstrip(), file=sys.stderr)
                raise
            time.sleep(DELAYS[attempt])


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('image')
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    args.output.unlink(missing_ok=True)
    try:
        result = verify(args.image)
    except subprocess.CalledProcessError as exc:
        sys.exit(exc.returncode)
    args.output.write_text(result + '\n', encoding='utf-8')
