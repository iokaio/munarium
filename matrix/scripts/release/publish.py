# SPDX-License-Identifier: Apache-2.0
"""Publish a previously validated OCI index with a checksum-pinned registry client."""
import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
import urllib.request
from pathlib import Path

from evidence import validate
from verify_signature import verify

REPO = 'docker.io/iokaio/munarium-matrix'
REGCTL_VERSION = '0.11.6'
REGCTL_SHA256 = '8e0e62a497fcdb8048d18aa927a139613176ba0531f412bc541044e28f9856bd'


def registry_client(path):
    url = f'https://github.com/regclient/regclient/releases/download/v{REGCTL_VERSION}/regctl-linux-amd64'
    with urllib.request.urlopen(url, timeout=120) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != REGCTL_SHA256:
        raise ValueError('registry client checksum mismatch')
    path.write_bytes(data); os.chmod(path, 0o700)


def invoke(binary, *args):
    return subprocess.run([str(binary), *args], check=True, capture_output=True, text=True).stdout.strip()


def tags(binary):
    result = json.loads(invoke(binary, 'tag', 'ls', REPO, '--format', '{{json .Tags}}'))
    if not isinstance(result, list) or any(not isinstance(tag, str) for tag in result):
        raise ValueError('registry tag listing is not a list of tags')
    return set(result)


def publish(binary, archive, audit, receipts, source, move_latest, signature_path):
    signature_path.unlink(missing_ok=True)
    with archive.open('rb') as stream:
        checksum = hashlib.file_digest(stream, 'sha256').hexdigest()
    problems = validate(audit, receipts, checksum, source)
    if problems:
        raise ValueError('; '.join(problems))
    version, revision, digest = audit['version'], audit['revision'], audit['digest']
    current = tags(binary)
    sha_tag = 'sha-' + revision
    old_digests = {tag: invoke(binary, 'image', 'digest', REPO + ':' + tag) for tag in sorted(current)}
    if version in current and old_digests[version] != digest:
        raise ValueError('existing version names a different digest')
    if sha_tag in current and old_digests[sha_tag] != digest:
        raise ValueError('existing source tag names a different digest')
    if sha_tag not in current:
        invoke(binary, 'image', 'import', REPO + ':' + sha_tag, str(archive))
    if invoke(binary, 'image', 'digest', REPO + ':' + sha_tag) != digest:
        raise ValueError('published source tag differs from audited index')
    image = REPO + '@' + digest
    invoke('cosign', 'sign', '--yes', image)
    verification = verify(image, invoke)
    signature_path.write_text(verification + '\n', encoding='utf-8')
    if invoke(binary, 'image', 'digest', REPO + ':' + sha_tag) != digest:
        raise ValueError('source tag changed before promotion')
    aliases = [version, version.rsplit('.', 1)[0]]
    if move_latest:
        aliases.append('latest')
    for alias in aliases:
        if alias != version or alias not in current:
            invoke(binary, 'image', 'copy', image, REPO + ':' + alias)
        if invoke(binary, 'image', 'digest', REPO + ':' + alias) != digest:
            raise ValueError(f'published tag {alias} differs from audited index')
    movable = {version.rsplit('.', 1)[0]} | ({'latest'} if move_latest else set())
    # Cosign may update a legacy signature tag or an OCI referrers fallback.
    movable.add('sha256-' + digest[7:] + '.sig')
    movable.add('sha256-' + digest[7:])
    for tag, previous in old_digests.items():
        if tag not in movable and invoke(binary, 'image', 'digest', REPO + ':' + tag) != previous:
            raise ValueError(f'previous tag {tag} changed during publication')
    return {'status': 'passed', 'image': image, 'version': version,
            'revision': revision, 'tags': [sha_tag] + aliases}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('archive', type=Path); parser.add_argument('evidence', type=Path)
    parser.add_argument('output', type=Path); parser.add_argument('--signature', type=Path, required=True)
    parser.add_argument('--move-latest', action='store_true')
    args = parser.parse_args()
    folder = args.evidence
    audit = json.loads((folder / 'audit.json').read_text(encoding='utf-8'))
    receipts = {(arch, kind): json.loads((folder / f'{kind}-{arch}.json').read_text(encoding='utf-8'))
                for arch in ('amd64', 'arm64') for kind in ('container', 'scan')}
    source = json.loads((folder / 'source-ci.json').read_text(encoding='utf-8'))
    with tempfile.TemporaryDirectory(prefix='matrix-regctl-') as tmp:
        client = Path(tmp) / 'regctl'; registry_client(client)
        result = publish(client, args.archive, audit, receipts, source, args.move_latest, args.signature)
    args.output.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
    print(result['image'])


if __name__ == '__main__':
    main()
