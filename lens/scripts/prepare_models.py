# SPDX-License-Identifier: Apache-2.0
"""Prepare verified model bundles for release builds; never used by Lens at runtime."""
import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import tempfile
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
MANIFESTS = ROOT / 'docs/design/gte-manifests'
NAMES = ('gte-modernbert-base-int8', 'gte-reranker-modernbert-base-int8',
         'gte-modernbert-base-f16', 'gte-reranker-modernbert-base-f16')
REVISIONS = {'gte-modernbert-base': 'e7f32e3c00f91d699e8c43b53106206bcc72bb22',
             'gte-reranker-modernbert-base': 'f7481e6055501a30fb19d090657df9ec1f79ab2c'}


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def listing(name):
    if name not in NAMES:
        raise ValueError('unknown model')
    raw = (MANIFESTS / (name + '.json')).read_bytes()
    manifest = json.loads(raw)
    family = name.rsplit('-', 1)[0]
    if (manifest.get('served_model') != name or manifest.get('upstream') != {
            'repository': 'Alibaba-NLP/' + family, 'revision': REVISIONS[family]}):
        raise ValueError('model identity mismatch')
    seen = set()
    for item in manifest['files']:
        path = PurePosixPath(item['path'])
        if (path.is_absolute() or str(path) != item['path'] or '..' in path.parts
                or '\\' in item['path'] or ':' in item['path'] or str(path) == '.'
                or not re.fullmatch(r'[a-f0-9]{64}', item['sha256'])
                or not isinstance(item['size'], int) or item['size'] <= 0 or str(path) in seen):
            raise ValueError('invalid manifest file')
        seen.add(str(path))
    return raw, manifest


def matches(path, item):
    return path.is_file() and path.stat().st_size == item['size'] and digest(path) == item['sha256']


def prepare(output, cache, seed=None, download=urllib.request.urlopen):
    output, cache = output.resolve(), cache.resolve()
    if output.is_relative_to(ROOT) or cache.is_relative_to(ROOT):
        raise ValueError('model files must remain outside the repository')
    cache.mkdir(parents=True, exist_ok=True)
    output.mkdir(parents=True, exist_ok=True)
    for name in NAMES:
        raw, manifest = listing(name)
        directory = output / name
        directory.mkdir(parents=True, exist_ok=True)
        for item in manifest['files']:
            path = PurePosixPath(item['path'])
            blob = cache / item['sha256']
            if not matches(blob, item):
                candidate = seed / name / path if seed else None
                with tempfile.NamedTemporaryFile(dir=cache, delete=False) as stream:
                    temporary = Path(stream.name)
                    try:
                        if candidate is not None and matches(candidate, item):
                            with candidate.open('rb') as source:
                                shutil.copyfileobj(source, stream)
                        else:
                            upstream = manifest['upstream']
                            url = 'https://huggingface.co/' + upstream['repository'] + '/resolve/' + upstream['revision'] + '/' + str(path)
                            with download(url, timeout=180) as source:
                                remaining = item['size']
                                while remaining:
                                    chunk = source.read(min(1024 * 1024, remaining))
                                    if not chunk:
                                        break
                                    stream.write(chunk)
                                    remaining -= len(chunk)
                                if source.read(1):
                                    raise ValueError('model file exceeds pinned size')
                    except BaseException:
                        stream.close()
                        temporary.unlink(missing_ok=True)
                        raise
                if not matches(temporary, item):
                    temporary.unlink(missing_ok=True)
                    raise ValueError('model file verification failed')
                temporary.replace(blob)
            destination = directory / path
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(blob, destination)
            if not matches(destination, item):
                raise ValueError('copied model file verification failed')
        (directory / 'lens-manifest.json').write_bytes(raw)
    print('Prepared all four verified model bundles')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--cache', type=Path, required=True)
    parser.add_argument('--seed', type=Path)
    args = parser.parse_args()
    prepare(args.output, args.cache, args.seed)
