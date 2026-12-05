# SPDX-License-Identifier: Apache-2.0
"""Combine independent release receipts and validate before publishing."""
import argparse
import json
import sys
from pathlib import Path

from evidence import BASELINE, audit_archive, hash_file, validate


def combine(archive, version, revision, source, amd64, arm64, upgrade):
    digest, _ = audit_archive(archive, version, revision)
    result = {'version': version, 'revision': revision, 'baseline': BASELINE,
              'index_digest': digest, 'archive_sha256': hash_file(archive),
              'source_ci': source, 'platforms': {'amd64': amd64, 'arm64': arm64},
              'upgrade': upgrade}
    validate(result, archive, version, revision)
    return result


def main():
    parser = argparse.ArgumentParser()
    for argument in ('archive', 'source', 'amd64', 'arm64', 'upgrade', 'output'):
        parser.add_argument('--' + argument, type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    args = parser.parse_args()
    try:
        read = lambda path: json.loads(path.read_text(encoding='utf-8'))
        result = combine(args.archive, args.version, args.revision, read(args.source), read(args.amd64), read(args.arm64), read(args.upgrade))
        args.output.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    except (ValueError, OSError, KeyError) as error:
        print(f'evidence combination failed: {error}', file=sys.stderr)
        return 1
    print('release evidence complete')
    return 0


if __name__ == '__main__':
    sys.exit(main())
