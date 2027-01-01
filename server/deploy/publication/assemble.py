# SPDX-License-Identifier: Apache-2.0
"""Assemble native OCI archives without a registry or credentials."""
import argparse
import hashlib
import json
import sys
import tarfile
from pathlib import Path

from evidence import PLATFORMS, audit_archive, require


def assemble(inputs, destination, version, revision, platforms=PLATFORMS, entrypoint='/munarium-server'):
    require(len(inputs) == len(platforms), 'one native archive for each platform required')
    require(all(p.resolve() != destination.resolve() for p in inputs), 'output must differ from input')
    blob_sources = {}
    descriptors = []
    opened = []
    try:
        for path, expected_arch in zip(inputs, platforms):
            tar = tarfile.open(path, 'r:*')
            opened.append(tar)
            entries = tar.getmembers()
            require(all(m.isfile() or m.isdir() for m in entries), 'unsupported archive member')
            names = [m.name.removeprefix('./') for m in entries if m.isfile()]
            require(len(names) == len(set(names)), 'duplicate archive member')
            files = dict(zip(names, (m for m in entries if m.isfile())))
            require('index.json' in files and 'oci-layout' in files, 'incomplete OCI layout')
            index = json.load(tar.extractfile(files['index.json']))
            require(index.get('schemaVersion') == 2, 'invalid index')
            candidates = index.get('manifests', [])
            if len(candidates) == 1 and candidates[0].get('mediaType') == 'application/vnd.oci.image.index.v1+json':
                nested = candidates[0]
                digest = nested['digest']
                require(digest.startswith('sha256:') and len(digest) == 71, 'invalid index digest')
                name = 'blobs/sha256/' + digest[7:]
                require(name in files, 'missing nested index')
                payload = tar.extractfile(files[name]).read()
                require(len(payload) == nested['size'] and hashlib.sha256(payload).hexdigest() == digest[7:], 'nested index integrity mismatch')
                candidates = json.loads(payload)['manifests']
            actual = [item.get('platform', {}).get('architecture') for item in candidates if item.get('platform', {}).get('os') == 'linux']
            require(actual == [expected_arch], f'{expected_arch}: input must contain exactly its native platform')
            descriptors.extend(candidates)
            for name, member in files.items():
                if name.startswith('blobs/sha256/'):
                    require(len(name) == len('blobs/sha256/') + 64, 'invalid blob path')
                    if name in blob_sources:
                        previous_tar, previous_member = blob_sources[name]
                        require(previous_member.size == member.size, 'conflicting blob size')
                    else:
                        blob_sources[name] = (tar, member)
        index_bytes = json.dumps({'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.index.v1+json', 'manifests': descriptors}, separators=(',', ':')).encode()
        digest = hashlib.sha256(index_bytes).hexdigest()
        root = json.dumps({'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.index.v1+json', 'manifests': [{'mediaType': 'application/vnd.oci.image.index.v1+json', 'digest': 'sha256:' + digest, 'size': len(index_bytes), 'annotations': {'org.opencontainers.image.ref.name': 'candidate'}}]}, separators=(',', ':')).encode()
        with tarfile.open(destination, 'w') as out:
            import io
            for name, payload in [('oci-layout', b'{"imageLayoutVersion":"1.0.0"}'), ('index.json', root), ('blobs/sha256/' + digest, index_bytes)]:
                info = tarfile.TarInfo(name)
                info.size = len(payload)
                out.addfile(info, io.BytesIO(payload))
            for name, (tar, member) in sorted(blob_sources.items()):
                stream = tar.extractfile(member)
                info = tarfile.TarInfo(name)
                info.size = member.size
                out.addfile(info, stream)
        return audit_archive(destination, version, revision, platforms, entrypoint)
    finally:
        for tar in opened:
            tar.close()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--amd64', type=Path, required=True)
    parser.add_argument('--arm64', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    args = parser.parse_args()
    try:
        index, platforms = assemble([args.amd64, args.arm64], args.output, args.version, args.revision)
    except (ValueError, OSError, tarfile.TarError, KeyError) as error:
        print(f'assembly failed: {error}', file=sys.stderr)
        return 1
    print(json.dumps({'index_digest': index, 'platforms': platforms}))
    return 0


if __name__ == '__main__':
    sys.exit(main())
