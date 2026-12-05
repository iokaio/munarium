# SPDX-License-Identifier: Apache-2.0
"""Extract a verified OCI layout without applying archive ownership or links."""
import contextlib
import hashlib
import json
import re
import shutil
import tarfile
import tempfile
from pathlib import Path, PurePosixPath

from evidence import DIGEST, require


@contextlib.contextmanager
def extracted_layout(archive, expected_index):
    require(DIGEST.fullmatch(expected_index) is not None, 'invalid audited index digest')
    with tempfile.TemporaryDirectory(prefix='munarium-oci-') as directory:
        root = Path(directory)
        seen = set()
        with tarfile.open(archive, 'r:*') as tar:
            for member in tar:
                name = member.name
                path = PurePosixPath(name)
                require(bool(name) and not path.is_absolute() and '\\' not in name and ':' not in name and '..' not in path.parts, 'unsafe archive path')
                require(member.isfile() or member.isdir(), 'unsupported archive member')
                require(bool(path.parts), 'empty archive path')
                normalized = path.as_posix()
                require(normalized not in seen, 'duplicate archive member')
                seen.add(normalized)
                target = root.joinpath(*path.parts)
                require(target.resolve().is_relative_to(root.resolve()), 'archive path escapes layout')
                if member.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                source = tar.extractfile(member)
                require(source is not None, 'unreadable archive member')
                with source, target.open('xb') as output:
                    shutil.copyfileobj(source, output)
                if len(path.parts) == 3 and path.parts[:2] == ('blobs', 'sha256'):
                    require(re.fullmatch(r'[0-9a-f]{64}', path.name) is not None, 'invalid blob name')
                    digest = hashlib.sha256()
                    with target.open('rb') as content:
                        for chunk in iter(lambda: content.read(1024 * 1024), b''):
                            digest.update(chunk)
                    require(digest.hexdigest() == path.name, 'extracted blob digest mismatch')
        index = json.loads((root / 'index.json').read_bytes())
        refs = index.get('manifests', [])
        require(len(refs) == 1 and refs[0].get('annotations', {}).get('org.opencontainers.image.ref.name') == 'candidate', 'invalid layout reference')
        ref = refs[0]
        require(ref.get('digest') == expected_index, 'extracted index digest differs from audit')
        blob = root / 'blobs' / 'sha256' / expected_index[7:]
        require(blob.is_file() and blob.stat().st_size == ref.get('size'), 'extracted index missing or wrong size')
        yield root
