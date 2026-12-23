# SPDX-License-Identifier: Apache-2.0
"""Describe all pinned model files for release evidence and SBOM."""
import hashlib
import json
from pathlib import Path
from prepare_models import NAMES, listing

items = []
for name in NAMES:
    raw, manifest = listing(name)
    items.append(('models/' + name + '/lens-manifest.json', hashlib.sha256(raw).hexdigest()))
    items.extend(('models/' + name + '/' + item['path'], item['sha256']) for item in manifest['files'])
with Path('release-evidence.txt').open('a', encoding='utf-8', newline='\n') as output:
    for path, digest in items:
        output.write(f'model-file={path} sha256={digest}\n')
sbom = {'bomFormat': 'CycloneDX', 'specVersion': '1.6', 'version': 1,
        'components': [{'type': 'file', 'name': path, 'hashes': [{'alg': 'SHA-256', 'content': digest}]} for path, digest in items]}
Path('sbom.cdx.json').write_text(json.dumps(sbom, indent=2) + '\n', encoding='utf-8')

with Path('release-evidence.txt').open('a', encoding='utf-8', newline='\n') as output:
    output.write('sbom-sha256=' + hashlib.sha256(Path('sbom.cdx.json').read_bytes()).hexdigest() + '\n')
