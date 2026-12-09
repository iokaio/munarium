# SPDX-License-Identifier: Apache-2.0
import copy
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import evidence


class EvidenceTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.archive = Path(self.temp.name) / 'candidate.tar'
        self.revision = 'a' * 40
        blobs = {}
        def descriptor(obj):
            data = json.dumps(obj, sort_keys=True).encode()
            digest = 'sha256:' + hashlib.sha256(data).hexdigest()
            blobs['blobs/sha256/' + digest[7:]] = data
            return {'digest': digest, 'size': len(data)}
        manifests = []
        self.manifests = {}
        for arch in ('amd64', 'arm64'):
            config = descriptor({'architecture': arch, 'os': 'linux', 'config': {'Labels': {
                'org.opencontainers.image.version': '1.6.0',
                'org.opencontainers.image.revision': self.revision, 'org.opencontainers.image.source': 'https://github.com/iokaio/munarium', 'org.opencontainers.image.licenses': 'Apache-2.0'}, 'User': 'nonroot', 'Entrypoint': ['/munarium-server']}})
            manifest = descriptor({'schemaVersion': 2, 'config': config, 'layers': [descriptor({'synthetic': 'layer'})]})
            self.manifests[arch] = manifest['digest']
            manifest['platform'] = {'os': 'linux', 'architecture': arch}
            manifests.append(manifest)
            layers = []
            for predicate in ('https://spdx.dev/Document', 'https://slsa.dev/provenance/v0.2'):
                layer = descriptor({'predicateType': predicate, 'subject': [{'digest': {'sha256': manifest['digest'][7:]}}]})
                layer['annotations'] = {'in-toto.io/predicate-type': predicate}
                layers.append(layer)
            attestation = descriptor({'schemaVersion': 2, 'config': descriptor({}), 'layers': layers})
            attestation['platform'] = {'os': 'unknown', 'architecture': 'unknown'}
            attestation['annotations'] = {'vnd.docker.reference.type': 'attestation-manifest', 'vnd.docker.reference.digest': manifest['digest']}
            manifests.append(attestation)
        index = json.dumps({'schemaVersion': 2, 'manifests': manifests}).encode()
        self.digest = 'sha256:' + hashlib.sha256(index).hexdigest()
        root = json.dumps({'schemaVersion': 2, 'manifests': [{'mediaType': 'application/vnd.oci.image.index.v1+json', 'digest': self.digest, 'size': len(index)}]}).encode()
        with tarfile.open(self.archive, 'w') as tar:
            for name, data in {'oci-layout': b'{"imageLayoutVersion":"1.0.0"}', 'index.json': root, 'blobs/sha256/' + self.digest[7:]: index, **blobs}.items():
                info = tarfile.TarInfo(name)
                info.size = len(data)
                tar.addfile(info, io.BytesIO(data))
        self.doc = {
            'version': '1.6.0', 'revision': self.revision, 'baseline': evidence.BASELINE,
            'archive_sha256': evidence.hash_file(self.archive), 'index_digest': self.digest,
            'source_ci': {'revision': self.revision, 'version': '1.6.0', 'checks': [{'name': name, 'id': i + 1, 'conclusion': 'success'} for i, name in enumerate(evidence.REQUIRED_CI)]},
            'platforms': {arch: {'revision': self.revision, 'index_digest': self.digest,
                'manifest_digest': self.manifests[arch], 'architecture': arch, 'stage': 'local',
                'checks': dict.fromkeys(evidence.PLATFORM_CHECKS, True)} for arch in ('amd64', 'arm64')},
            'upgrade': {'revision': self.revision, 'index_digest': self.digest,
                'baseline': evidence.BASELINE, 'checks': dict.fromkeys(evidence.UPGRADE_CHECKS, True)},
        }

    def check(self, document):
        evidence.validate(document, self.archive, '1.6.0', self.revision)

    def test_complete(self):
        self.check(self.doc)

    def test_requires_success_for_each_new_upgrade_check(self):
        for check in ('migration-0100-applied', 'migration-0101-applied',
                      'migration-0102-applied', 'migration-0103-applied',
                      'tls-default-refuses-plaintext', 'tls-opt-out-starts'):
            for missing in (True, False):
                with self.subTest(check=check, missing=missing), self.assertRaises(ValueError):
                    document = copy.deepcopy(self.doc)
                    if missing:
                        del document['upgrade']['checks'][check]
                    else:
                        document['upgrade']['checks'][check] = False
                    self.check(document)

    def test_workflow_uses_the_reviewed_153_baseline_for_all_three_pins(self):
        digest = 'sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb'
        baseline = 'docker.io/iokaio/munarium@' + digest
        self.assertEqual(evidence.BASELINE, baseline)
        workflow = Path(__file__).resolve().parents[3] / '.github/workflows/server-release.yml'
        lines = [line.strip() for line in workflow.read_text(encoding='utf-8').splitlines()]
        for pin in (f'default: {baseline}', f"""test "$BASELINE" = '{baseline}'""",
                    f"""test "$digest" = '{digest}'"""):
            with self.subTest(pin=pin):
                self.assertEqual(lines.count(pin), 1)

    def test_rejects_incomplete_or_wrong_evidence(self):
        changes = [
            lambda x: x.update(archive_sha256='sha256:' + '0' * 64),
            lambda x: x['platforms'].pop('arm64'),
            lambda x: x['platforms']['amd64'].update(stage='pulled'),
            lambda x: x['platforms']['arm64'].update(architecture='amd64'),
            lambda x: x['platforms']['amd64']['checks'].update({'cli': False}),
            lambda x: x['upgrade'].update(baseline='docker.io/iokaio/munarium@sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89'),
            lambda x: x.update(version='1.5.3'),
            lambda x: x['source_ci']['checks'].pop(),
            lambda x: x['source_ci']['checks'][0].update(conclusion='failure'),
            lambda x: x['upgrade']['checks'].pop('process-reopen'),
            lambda x: x['upgrade']['checks'].pop('migration-0092-applied'),
            lambda x: x['upgrade']['checks'].update({'migration-0092-applied': False}),
            lambda x: x['upgrade']['checks'].pop('legacy-1024-fixture-searchable-after-upgrade'),
            lambda x: x['upgrade']['checks'].update({'semantic-768-fixture-searchable-after-upgrade': False}),
            lambda x: x['upgrade']['checks'].pop('legacy-1024-fixture-searchable-after-restore'),
            lambda x: x['upgrade']['checks'].update({'semantic-768-fixture-searchable-after-restore': False}),
            lambda x: x['platforms']['arm64'].update(index_digest='sha256:' + '0' * 64),
        ]
        for change in changes:
            with self.subTest(change=change), self.assertRaises(ValueError):
                broken = copy.deepcopy(self.doc)
                change(broken)
                self.check(broken)

    def test_tag_not_on_main(self):
        import subprocess
        with patch.object(evidence.subprocess, 'run') as run:
            run.side_effect = [subprocess.CompletedProcess([], 0, 'tag\n'),
                               subprocess.CompletedProcess([], 0, self.revision + '\n'),
                               subprocess.CalledProcessError(1, 'git')]
            with self.assertRaises(subprocess.CalledProcessError):
                evidence.tag_on_main('v1.6.0', self.revision)


if __name__ == '__main__':
    unittest.main()
