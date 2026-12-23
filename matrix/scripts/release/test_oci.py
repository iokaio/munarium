# SPDX-License-Identifier: Apache-2.0
import base64
import io
import json
import struct
import tarfile
import tempfile
import unittest
from pathlib import Path

from oci import assemble, audit, blob, digest, packed, read_archive, write_archive


class ArchiveTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name)
        self.revision = 'a' * 40
        self.version = '1.5.0'
        for arch in ('amd64', 'arm64'):
            self.make_platform(arch)
        self.archive = self.root / 'combined.tar'
        assemble([self.root / 'amd64.tar', self.root / 'arm64.tar'], self.archive)

    def tearDown(self):
        self.temp.cleanup()

    def make_platform(self, arch, bad_subject=False, nested=False, context_statement=False):
        files = {'oci-layout': packed({'imageLayoutVersion': '1.0.0'})}
        def add(data):
            d = digest(data); files['blobs/sha256/' + d[7:]] = data
            return {'digest': d, 'size': len(data)}
        layer = io.BytesIO()
        with tarfile.open(fileobj=layer, mode='w') as tar:
            for name in ('munarium-matrix', 'mxctl', 'usr/share/licenses/munarium-matrix/LICENSE', 'usr/share/licenses/munarium-matrix/NOTICE', 'usr/share/licenses/munarium-matrix/THIRD_PARTY_NOTICES.md'):
                data = bytearray(20); data[:4] = b'\x7fELF'; struct.pack_into('<H', data, 18, {'amd64': 62, 'arm64': 183}[arch])
                info = tarfile.TarInfo(name); info.size = len(data); tar.addfile(info, io.BytesIO(data))
        raw = layer.getvalue()
        labels = {'org.opencontainers.image.source': 'https://github.com/iokaio/munarium-matrix', 'org.opencontainers.image.version': self.version, 'org.opencontainers.image.revision': self.revision}
        config = add(packed({'os': 'linux', 'architecture': arch, 'config': {'Labels': labels, 'User': 'nonroot', 'Entrypoint': ['/munarium-matrix']}, 'rootfs': {'diff_ids': [digest(raw)]}}))
        manifest = add(packed({'config': config, 'layers': [add(raw)]}))
        manifest['platform'] = {'os': 'linux', 'architecture': arch}
        subject = '0' * 64 if bad_subject else manifest['digest'][7:]
        statement1 = add(packed({'subject': [{'digest': {'sha256': subject}}], 'predicateType': 'https://spdx.dev/Document', 'predicate': {'packages': [{'name': n} for n in ('serde', 'sqlx', 'tokio')]}}))
        statement2 = add(packed({'subject': [{'digest': {'sha256': subject}}], 'predicateType': 'https://slsa.dev/provenance/v1', 'predicate': {}}))
        statements = [statement1, statement2]
        if context_statement:
            statements.append(add(packed({'subject': [{'digest': {'sha256': 'f' * 64}}], 'predicateType': 'https://spdx.dev/Document', 'predicate': {'packages': []}})))
        att = add(packed({'config': add(b'{}'), 'layers': statements}))
        att['annotations'] = {'vnd.docker.reference.type': 'attestation-manifest', 'vnd.docker.reference.digest': manifest['digest']}
        manifests = [manifest, att]
        if nested:
            wrapped = add(packed({'schemaVersion': 2, 'manifests': manifests}))
            wrapped['mediaType'] = 'application/vnd.oci.image.index.v1+json'
            manifests = [wrapped]
        files['index.json'] = packed({'schemaVersion': 2, 'manifests': manifests})
        write_archive(self.root / (arch + '.tar'), files)

    def test_assembly_and_audit(self):
        result = audit(self.archive, self.revision, self.version, self.root / 'audit')
        self.assertEqual(set(result['platforms']), {'amd64', 'arm64'})
        self.assertTrue((self.root / 'audit' / 'arm64.docker.tar').exists())

    def test_identity_and_tampering(self):
        with self.assertRaises(ValueError):
            audit(self.archive, 'b' * 40, self.version, self.root / 'audit')
        files = read_archive(self.archive)
        name = next(n for n in files if n.startswith('blobs/'))
        files[name] += b'tampered'
        write_archive(self.archive, files)
        with self.assertRaises(ValueError):
            audit(self.archive, self.revision, self.version, self.root / 'audit')

    def test_nested_platform_indexes(self):
        self.make_platform("amd64", nested=True)
        self.make_platform("arm64", nested=True)
        assemble([self.root / "amd64.tar", self.root / "arm64.tar"], self.archive)
        self.assertEqual(set(audit(self.archive, self.revision, self.version, self.root / "audit")["platforms"]), {"amd64", "arm64"})

    def test_additional_context_sbom_is_allowed(self):
        self.make_platform("arm64", context_statement=True)
        assemble([self.root / "amd64.tar", self.root / "arm64.tar"], self.archive)
        audit(self.archive, self.revision, self.version, self.root / "audit")

    def test_wrong_attestation_subject(self):
        self.make_platform("arm64", bad_subject=True)
        assemble([self.root / "amd64.tar", self.root / "arm64.tar"], self.archive)
        with self.assertRaises(ValueError):
            audit(self.archive, self.revision, self.version, self.root / "audit")

    def test_duplicate_architecture(self):
        assemble([self.root / 'amd64.tar', self.root / 'amd64.tar'], self.archive)
        with self.assertRaises(ValueError):
            audit(self.archive, self.revision, self.version, self.root / 'audit')

    def test_inline_descriptor_is_verified(self):
        data = b"{}"
        descriptor = {"digest": digest(data), "size": len(data), "data": base64.b64encode(data).decode()}
        self.assertEqual(blob({}, descriptor), data)
        with self.assertRaises(ValueError):
            blob({"blobs/sha256/" + descriptor["digest"][7:]: b"different"}, descriptor)
        descriptor["digest"] = "sha256:" + "0" * 64
        with self.assertRaises(ValueError):
            blob({}, descriptor)

    def test_bad_descriptor_size(self):
        files = read_archive(self.archive)
        layout = json.loads(files['index.json']); layout['manifests'][0]['size'] += 1
        files['index.json'] = packed(layout); write_archive(self.archive, files)
        with self.assertRaises(ValueError):
            audit(self.archive, self.revision, self.version, self.root / 'audit')


if __name__ == '__main__':
    unittest.main()
