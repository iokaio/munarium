# SPDX-License-Identifier: Apache-2.0
"""Assemble and inspect OCI archives without registry access."""
import argparse
import base64
import gzip
import hashlib
import io
import json
import re
import struct
import tarfile
from pathlib import Path

DIGEST = re.compile(r'^sha256:[0-9a-f]{64}$')
ARCHES = {'amd64': 62, 'arm64': 183}


def demand(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return 'sha256:' + hashlib.sha256(data).hexdigest()


def packed(value):
    return json.dumps(value, sort_keys=True, separators=(',', ':')).encode()


def read_archive(path):
    files = {}
    with tarfile.open(path, 'r:') as archive:
        for member in archive:
            name = member.name.removeprefix('./')
            if member.isdir():
                continue
            demand(member.isfile() and (name in ('index.json', 'oci-layout') or re.fullmatch(r'blobs/sha256/[0-9a-f]{64}', name)), 'unexpected archive member')
            demand(name not in files, 'duplicate archive member')
            files[name] = archive.extractfile(member).read()
    demand('index.json' in files and 'oci-layout' in files, 'missing OCI layout')
    demand(json.loads(files['oci-layout']) == {'imageLayoutVersion': '1.0.0'}, 'invalid OCI layout')
    for name, data in files.items():
        if name.startswith('blobs/'):
            demand(name == 'blobs/sha256/' + hashlib.sha256(data).hexdigest(), 'blob hash mismatch')
    return files


def blob(files, descriptor):
    value = descriptor['digest']
    demand(bool(DIGEST.fullmatch(value)), 'invalid descriptor digest')
    name = 'blobs/sha256/' + value[7:]
    data = files.get(name)
    if 'data' in descriptor:
        inline = base64.b64decode(descriptor['data'], validate=True)
        demand(data is None or data == inline, 'inline descriptor differs from blob')
        data = inline
    demand(data is not None, 'descriptor blob missing')
    demand(len(data) == descriptor['size'] and digest(data) == value, 'descriptor mismatch')
    return data


def write_archive(path, files):
    with tarfile.open(path, 'w') as archive:
        for name, data in sorted(files.items()):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o644
            archive.addfile(info, io.BytesIO(data))


def assemble(paths, output):
    combined = {'oci-layout': packed({'imageLayoutVersion': '1.0.0'})}
    descriptors = []
    for path in paths:
        files = read_archive(path)
        index = json.loads(files['index.json'])
        demand(index.get('schemaVersion') == 2, 'invalid input index')
        for descriptor in index['manifests']:
            if descriptor.get('mediaType') == 'application/vnd.oci.image.index.v1+json':
                nested = json.loads(blob(files, descriptor))
                demand(nested.get('schemaVersion') == 2 and isinstance(nested.get('manifests'), list), 'invalid nested index')
                descriptors.extend(nested['manifests'])
            else:
                descriptors.append(descriptor)
        for name, data in files.items():
            if name.startswith('blobs/'):
                if name in combined:
                    demand(combined[name] == data, 'blob collision')
                combined[name] = data
    root = packed({'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.index.v1+json', 'manifests': descriptors})
    root_digest = digest(root)
    combined['blobs/sha256/' + root_digest[7:]] = root
    combined['index.json'] = packed({'schemaVersion': 2, 'manifests': [{'mediaType': 'application/vnd.oci.image.index.v1+json', 'digest': root_digest, 'size': len(root)}]})
    write_archive(output, combined)


def audit(path, revision, version, output):
    demand(bool(re.fullmatch(r'[0-9a-f]{40}', revision)), 'invalid revision')
    demand(bool(re.fullmatch(r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)', version)), 'invalid version')
    files = read_archive(path)
    layout = json.loads(files['index.json'])
    demand(layout.get('schemaVersion') == 2 and len(layout['manifests']) == 1, 'expected one root index')
    root_descriptor = layout['manifests'][0]
    root = json.loads(blob(files, root_descriptor))
    demand(root.get('schemaVersion') == 2 and 'manifests' in root, 'invalid root index')
    images = [d for d in root['manifests'] if d.get('platform', {}).get('os') == 'linux']
    attestations = [d for d in root['manifests'] if d.get('annotations', {}).get('vnd.docker.reference.type') == 'attestation-manifest']
    demand(len(images) == 2 and sorted(d['platform']['architecture'] for d in images) == sorted(ARCHES), 'expected exactly two native platforms')
    demand(len(images) + len(attestations) == len(root['manifests']), 'unexpected index descriptor')
    output.mkdir(parents=True, exist_ok=True)
    evidence = {'status': 'passed', 'revision': revision, 'version': version,
                'digest': root_descriptor['digest'], 'archive_sha256': hashlib.sha256(path.read_bytes()).hexdigest(), 'platforms': {}}
    for image in images:
        arch = image['platform']['architecture']
        manifest = json.loads(blob(files, image))
        config_bytes = blob(files, manifest['config'])
        config = json.loads(config_bytes)
        demand(config['os'] == 'linux' and config['architecture'] == arch, 'config platform mismatch')
        settings = config['config']
        labels = settings['Labels']
        demand(labels.get('org.opencontainers.image.source') == 'https://github.com/iokaio/munarium-matrix' and labels.get('org.opencontainers.image.version') == version and labels.get('org.opencontainers.image.revision') == revision, 'image identity mismatch')
        demand(settings.get('User') in ('nonroot', '65532', '65532:65532') and settings.get('Entrypoint') == ['/munarium-matrix'], 'image runtime identity mismatch')
        layers, seen, diff_ids = [], set(), []
        for layer in manifest['layers']:
            compressed = blob(files, layer)
            raw = gzip.decompress(compressed) if compressed.startswith(b'\x1f\x8b') else compressed
            diff_ids.append(digest(raw)); layers.append(raw)
            with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as filesystem:
                for member in filesystem:
                    name = member.name.removeprefix('./').lstrip('/')
                    demand('..' not in name.split('/') and not any(part in name.lower() for part in ('.env', 'appsettings.secrets', 'munarium-enterprise')), 'forbidden image path')
                    basename = name.rsplit('/', 1)[-1]
                    if basename.startswith('.wh.'):
                        target = name[:len(name) - len(basename)] + basename[4:]
                        seen = {n for n in seen if n != target and not n.startswith(target + '/')}
                    elif name in seen:
                        seen.remove(name)
                    if member.isfile() and not basename.startswith('.wh.'):
                        if name in ('munarium-matrix', 'mxctl'):
                            executable = filesystem.extractfile(member).read(20)
                            demand(len(executable) >= 20 and executable[:4] == b'\x7fELF' and struct.unpack_from('<H', executable, 18)[0] == ARCHES[arch], 'executable architecture mismatch')
                        seen.add(name)
        required = {'munarium-matrix', 'mxctl'} | {'usr/share/licenses/munarium-matrix/' + n for n in ('LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md')}
        demand(required <= seen and config['rootfs']['diff_ids'] == diff_ids, 'missing files or layer diff IDs mismatch')
        image_predicates, packages = set(), set()
        for att in attestations:
            if att['annotations'].get('vnd.docker.reference.digest') != image['digest']:
                continue
            statement_manifest = json.loads(blob(files, att))
            blob(files, statement_manifest['config'])
            for layer in statement_manifest['layers']:
                statement = json.loads(blob(files, layer))
                subjects = statement.get('subject', [])
                if any(subject.get('digest', {}).get('sha256') == image['digest'][7:] for subject in subjects):
                    image_predicates.add(statement['predicateType'])
                if 'spdx' in statement['predicateType'].lower():
                    packages.update(p['name'] for p in statement['predicate'].get('packages', []))
        demand(any('spdx' in p.lower() for p in image_predicates) and any('slsa.dev/provenance' in p for p in image_predicates) and {'serde', 'sqlx', 'tokio'} <= packages, 'missing SBOM or provenance')
        docker_files = {manifest['config']['digest'][7:] + '.json': config_bytes}
        names = []
        for number, raw in enumerate(layers):
            name = f'layer-{number}/layer.tar'; names.append(name); docker_files[name] = raw
        tag = f'munarium-matrix-release:{arch}'
        docker_files['manifest.json'] = packed([{'Config': manifest['config']['digest'][7:] + '.json', 'RepoTags': [tag], 'Layers': names}])
        write_archive(output / f'{arch}.docker.tar', docker_files)
        evidence['platforms'][arch] = {'manifest': image['digest'], 'config': manifest['config']['digest'], 'image': tag}
    (output / 'audit.json').write_text(json.dumps(evidence, indent=2) + '\n', encoding='utf-8')
    return evidence


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest='command', required=True)
    a = sub.add_parser('assemble'); a.add_argument('output', type=Path); a.add_argument('archives', type=Path, nargs=2)
    a = sub.add_parser('audit'); a.add_argument('archive', type=Path); a.add_argument('output', type=Path); a.add_argument('--revision', required=True); a.add_argument('--version', required=True)
    args = parser.parse_args()
    if args.command == 'assemble':
        assemble(args.archives, args.output)
    else:
        audit(args.archive, args.revision, args.version, args.output)


if __name__ == '__main__':
    main()
