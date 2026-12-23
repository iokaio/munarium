# SPDX-License-Identifier: Apache-2.0
"""Verify release model directories and produce a model inventory."""
import argparse
import hashlib
import json
from pathlib import Path
from prepare_models import NAMES, listing, matches


def verify(root, names):
    inventory = []
    for name in names:
        raw, manifest = listing(name)
        directory = root / name
        if (directory / 'lens-manifest.json').read_bytes() != raw:
            raise ValueError('manifest mismatch: ' + name)
        inventory.append((name + '/lens-manifest.json', hashlib.sha256(raw).hexdigest()))
        for item in manifest['files']:
            if not matches(directory / item['path'], item):
                raise ValueError('model verification failed: ' + name + '/' + item['path'])
            inventory.append((name + '/' + item['path'], item['sha256']))
    return inventory


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, required=True)
    parser.add_argument('--precision', choices=['int8', 'all'], default='all')
    parser.add_argument('--inventory', type=Path)
    args = parser.parse_args()
    names = [n for n in NAMES if args.precision == 'all' or n.endswith('-int8')]
    inventory = verify(args.root, names)
    if args.inventory:
        args.inventory.write_text(json.dumps({'models': [{'path': p, 'sha256': d} for p, d in inventory]}, indent=2) + '\n', encoding='utf-8')
    print('Verified model files:', len(inventory))

if __name__ == '__main__':
    main()
