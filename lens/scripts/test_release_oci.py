# SPDX-License-Identifier: Apache-2.0
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from release_oci import MANIFEST, SOURCE, assemble, encode, verify, verify_cuda


def blob(root, data, media):
    digest = hashlib.sha256(data).hexdigest()
    (root / 'blobs' / 'sha256' / digest).write_bytes(data)
    return {'mediaType': media, 'digest': 'sha256:' + digest, 'size': len(data)}


def platform(root, arch, source=SOURCE):
    (root / 'blobs' / 'sha256').mkdir(parents=True)
    config = blob(root, encode({'os': 'linux', 'architecture': arch,
                                'config': {'Labels': {'org.opencontainers.image.source': source}}}), 'config')
    layer = blob(root, b'synthetic layer', 'layer')
    manifest = blob(root, encode({'schemaVersion': 2, 'config': config, 'layers': [layer]}), MANIFEST)
    (root / 'index.json').write_text(json.dumps({'schemaVersion': 2, 'manifests': [manifest]}))


class OciTest(unittest.TestCase):
    def test_rejects_image_linked_to_another_repository(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            platform(root / 'amd', 'amd64', 'https://example.invalid/other')
            platform(root / 'arm', 'arm64')
            with self.assertRaisesRegex(ValueError, 'source label'):
                assemble(root / 'amd', root / 'arm', root / 'out')

    def test_cuda_single_platform_and_digest(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name) / 'cuda'
            platform(root, 'amd64')
            index = json.loads((root / 'index.json').read_text())
            index['manifests'][0]['annotations'] = {'org.opencontainers.image.ref.name': 'release'}
            (root / 'index.json').write_text(json.dumps(index))
            digest = verify_cuda(root)
            self.assertEqual(verify_cuda(root, digest), digest)
            with self.assertRaises(ValueError):
                verify_cuda(root, 'sha256:' + '0' * 64)
            index['manifests'][0]['annotations'] = {}
            (root / 'index.json').write_text(json.dumps(index))
            with self.assertRaises(ValueError):
                verify_cuda(root)

    def test_cuda_rejects_wrong_architecture_and_modified_layer(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name) / 'cuda'
            platform(root, 'arm64')
            index = json.loads((root / 'index.json').read_text())
            index['manifests'][0]['annotations'] = {'org.opencontainers.image.ref.name': 'release'}
            (root / 'index.json').write_text(json.dumps(index))
            with self.assertRaises(ValueError):
                verify_cuda(root)
        with tempfile.TemporaryDirectory() as name:
            root = Path(name) / 'cuda'
            platform(root, 'amd64')
            index = json.loads((root / 'index.json').read_text())
            index['manifests'][0]['annotations'] = {'org.opencontainers.image.ref.name': 'release'}
            (root / 'index.json').write_text(json.dumps(index))
            (root / 'blobs' / 'sha256' / hashlib.sha256(b'synthetic layer').hexdigest()).write_bytes(b'changed')
            with self.assertRaises(ValueError):
                verify_cuda(root)

    def test_assembly_and_tampering(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            platform(root / 'amd', 'amd64')
            platform(root / 'arm', 'arm64')
            digest = assemble(root / 'amd', root / 'arm', root / 'out')
            verify(root / 'out', digest)
            with self.assertRaises(ValueError):
                verify(root / 'out', 'sha256:' + '0' * 64)
            (root / 'out' / 'blobs' / 'sha256' / digest[7:]).write_bytes(b'tampered')
            with self.assertRaises(ValueError):
                verify(root / 'out', digest)

    def test_tampered_layer_fails(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            platform(root / 'amd', 'amd64')
            platform(root / 'arm', 'arm64')
            digest = assemble(root / 'amd', root / 'arm', root / 'out')
            layer_digest = hashlib.sha256(b'synthetic layer').hexdigest()
            (root / 'out' / 'blobs' / 'sha256' / layer_digest).write_bytes(b'altered layer')
            with self.assertRaises(ValueError):
                verify(root / 'out', digest)

    def test_wrong_architecture_fails(self):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            platform(root / 'amd', 'arm64')
            platform(root / 'arm', 'arm64')
            with self.assertRaises(ValueError):
                assemble(root / 'amd', root / 'arm', root / 'out')


if __name__ == '__main__':
    unittest.main()
