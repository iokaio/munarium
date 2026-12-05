# SPDX-License-Identifier: Apache-2.0
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

from assemble import assemble


def fixture(path, arch, revision, include_attestation=True):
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
        layer = descriptor({'predicateType': predicate, 'subject': [{'digest': {'sha256': manifest['digest'][7:]}}]})
        layer['annotations'] = {'in-toto.io/predicate-type': predicate}
        layers.append(layer)
    attestation = descriptor({'schemaVersion': 2, 'config': descriptor({}), 'layers': layers})
    attestation['platform'] = {'os': 'unknown', 'architecture': 'unknown'}
    attestation['annotations'] = {'vnd.docker.reference.type': 'attestation-manifest', 'vnd.docker.reference.digest': manifest['digest']}
    index = json.dumps({'schemaVersion': 2, 'manifests': [manifest, attestation] if include_attestation else [manifest]}).encode()
    with tarfile.open(path, 'w') as tar:
        for name, payload in {'index.json': index, 'oci-layout': b'{}', **blobs}.items():
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tar.addfile(info, io.BytesIO(payload))


class AssemblyTest(unittest.TestCase):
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
