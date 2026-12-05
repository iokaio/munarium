# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

from assemble import assemble


def fixture(path, arch, revision, include_attestation=True, buildx=False, binding='valid'):
    blobs = {}
    def descriptor(obj):
        data = json.dumps(obj).encode()
        digest = 'sha256:' + hashlib.sha256(data).hexdigest()
        blobs['blobs/sha256/' + digest[7:]] = data
        return {'digest': digest, 'size': len(data)}
    config = descriptor({'architecture': arch, 'os': 'linux', 'config': {'Labels': {
        'org.opencontainers.image.version': '1.5.1', 'org.opencontainers.image.revision': revision, 'org.opencontainers.image.source': 'https://github.com/iokaio/munarium', 'org.opencontainers.image.licenses': 'Apache-2.0'}, 'User': 'nonroot', 'Entrypoint': ['/munarium-server']}})
    manifest = descriptor({'schemaVersion': 2, 'config': config, 'layers': [descriptor({'synthetic': 'layer'})]})
    manifest['platform'] = {'os': 'linux', 'architecture': arch}
    layers = []
    for predicate in ('https://spdx.dev/Document', 'https://slsa.dev/provenance/v0.2'):
        statement_subject = [{'digest': {'sha256': 'f' * 64}}] if binding == 'wrong_statement' else ([] if buildx else [{'digest': {'sha256': manifest['digest'][7:]}}])
        layer = descriptor({'predicateType': predicate, 'subject': statement_subject})
        layer['annotations'] = {'in-toto.io/predicate-type': predicate}
        layers.append(layer)
    attestation_manifest = {'schemaVersion': 2, 'config': descriptor({}), 'layers': layers}
    if buildx and binding != 'missing':
        attestation_manifest['subject'] = {'digest': manifest['digest'] if binding != 'wrong' else 'sha256:' + 'f' * 64, 'size': manifest['size'] + (1 if binding == 'wrong_size' else 0), 'mediaType': 'application/vnd.oci.image.manifest.v1+json'}
    attestation = descriptor(attestation_manifest)
    attestation['platform'] = {'os': 'unknown', 'architecture': 'unknown'}
    attestation['annotations'] = {'vnd.docker.reference.type': 'attestation-manifest', 'vnd.docker.reference.digest': 'sha256:' + 'f' * 64 if binding == 'wrong_descriptor' else manifest['digest']}
    if binding == 'missing_descriptor':
        del attestation['annotations']['vnd.docker.reference.digest']
    index_obj = {'schemaVersion': 2, 'manifests': [manifest, attestation] if include_attestation else [manifest]}
    if buildx:
        nested = descriptor(index_obj)
        nested['mediaType'] = 'application/vnd.oci.image.index.v1+json'
        index_obj = {'schemaVersion': 2, 'manifests': [nested]}
    index = json.dumps(index_obj).encode()
    with tarfile.open(path, 'w') as tar:
        for name, payload in {'index.json': index, 'oci-layout': b'{}', **blobs}.items():
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tar.addfile(info, io.BytesIO(payload))


class AssemblyTest(unittest.TestCase):
    def test_hosted_buildx_manifest_binding(self):
        with tempfile.TemporaryDirectory() as d:
            amd, arm, output = [Path(d) / name for name in ('amd.tar', 'arm.tar', 'out.tar')]
            fixture(amd, 'amd64', 'a' * 40, buildx=True)
            fixture(arm, 'arm64', 'a' * 40, buildx=True)
            _, platforms = assemble([amd, arm], output, '1.5.1', 'a' * 40)
            self.assertEqual(set(platforms), {'amd64', 'arm64'})
            for binding in ('missing', 'wrong', 'wrong_size', 'wrong_descriptor', 'missing_descriptor', 'wrong_statement'):
                fixture(arm, 'arm64', 'a' * 40, buildx=True, binding=binding)
                with self.subTest(binding=binding), self.assertRaises(ValueError):
                    assemble([amd, arm], output, '1.5.1', 'a' * 40)

    def test_assembly_and_missing_platform(self):
        with tempfile.TemporaryDirectory() as d:
            amd, arm, output = [Path(d) / name for name in ('amd.tar', 'arm.tar', 'out.tar')]
            fixture(amd, 'amd64', 'a' * 40)
            fixture(arm, 'arm64', 'a' * 40)
            digest, platforms = assemble([amd, arm], output, '1.5.1', 'a' * 40)
            self.assertEqual(set(platforms), {'amd64', 'arm64'})
            self.assertTrue(digest.startswith('sha256:'))
            with self.assertRaises(ValueError):
                assemble([arm, amd], output, '1.5.1', 'a' * 40)
            with self.assertRaises(ValueError):
                assemble([amd, amd], output, '1.5.1', 'a' * 40)
            fixture(arm, 'arm64', 'a' * 40, include_attestation=False)
            with self.assertRaises(ValueError):
                assemble([amd, arm], output, '1.5.1', 'a' * 40)


if __name__ == '__main__':
    unittest.main()
