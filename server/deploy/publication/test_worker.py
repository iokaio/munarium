# SPDX-License-Identifier: Apache-2.0
"""Negative controls for the worker's release record, certification and tags."""
import copy
import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
from contextlib import nullcontext
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import evidence
import worker
from test_registry import FakeRegistry

VERSION = '1.7.0'
REVISION = 'a' * 40


def on(day):
    """Run with this UTC day as today."""
    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return datetime.fromisoformat(day + 'T23:59:59').replace(tzinfo=tz or timezone.utc)
    return patch.object(worker, 'datetime', Clock)


def scan_report(image, *findings, **fields):
    """What Trivy writes for the worker's packages and these findings."""
    return {'SchemaVersion': 2, 'ArtifactName': image, 'Results': [
        {'Class': 'os-pkgs', 'Type': 'debian', 'Packages': [{'Name': 'libc6'}, {'Name': 'libgcc-s1'}], 'Vulnerabilities': list(findings), **fields}]}


def finding(**fields):
    return {'VulnerabilityID': 'CVE-2026-146838', 'PkgName': 'libc6', 'InstalledVersion': '2.36-9+deb12u15', 'Status': 'affected', 'Severity': 'HIGH', **fields}


def tar_bytes(files):
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode='w:gz') as tar:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return output.getvalue()


def image_archive(path, platforms, entrypoint, binary, version=VERSION):
    """Write the archive that buildx gives for one image with its attestations."""
    blobs, manifests = {}, []

    def blob(data, **fields):
        data = data if isinstance(data, bytes) else json.dumps(data).encode()
        digest = hashlib.sha256(data).hexdigest()
        blobs['blobs/sha256/' + digest] = data
        return {'digest': 'sha256:' + digest, 'size': len(data), **fields}

    for arch in platforms:
        labels = {'version': version, 'revision': REVISION, 'source': 'https://github.com/iokaio/munarium', 'licenses': 'Apache-2.0'}
        config = blob({'architecture': arch, 'os': 'linux', 'config': {
            'User': '65532:65532', 'Entrypoint': [entrypoint],
            'Labels': {'org.opencontainers.image.' + name: value for name, value in labels.items()}}})
        layer = blob(tar_bytes({entrypoint.lstrip('/'): binary + arch.encode()}))
        manifest = blob({'schemaVersion': 2, 'config': config, 'layers': [layer]}, platform={'os': 'linux', 'architecture': arch})
        statements = [blob({'predicateType': kind, 'subject': [{'digest': {'sha256': manifest['digest'][7:]}}]}, annotations={'in-toto.io/predicate-type': kind})
                      for kind in ('https://spdx.dev/Document', 'https://slsa.dev/provenance/v1')]
        manifests += [manifest, blob({'schemaVersion': 2, 'config': blob({}), 'layers': statements}, platform={'os': 'unknown', 'architecture': 'unknown'}, annotations={
            'vnd.docker.reference.type': 'attestation-manifest', 'vnd.docker.reference.digest': manifest['digest']})]
    index = blob({'schemaVersion': 2, 'manifests': manifests}, mediaType='application/vnd.oci.image.index.v1+json')
    root = json.dumps({'schemaVersion': 2, 'manifests': [index]}).encode()
    with tarfile.open(path, 'w') as tar:
        for name, data in {'oci-layout': b'{"imageLayoutVersion":"1.0.0"}', 'index.json': root, **blobs}.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return path


class WorkerTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        clock = on('2027-01-02')
        clock.start()
        self.addCleanup(clock.stop)
        self.root = Path(temp.name)
        native = image_archive(self.root / 'native.tar', ('amd64',), '/worker', b'worker')
        self.server = image_archive(self.root / 'server.tar', ('amd64', 'arm64'), '/munarium-server', b'server' + worker.CODE_MODE)
        self.archive = self.root / 'worker.tar'
        self.index, manifests = worker.assemble([native], self.archive, VERSION, REVISION, worker.PLATFORMS, worker.ENTRYPOINT)
        self.receipt = {'revision': REVISION, 'index_digest': self.index, 'manifest_digest': manifests['amd64'], 'architecture': 'amd64', 'stage': 'local', 'checks': dict.fromkeys(worker.CHECKS, True), 'exceptions': list(worker.EXCEPTIONS)}
        self.source = {'revision': REVISION, 'version': VERSION, 'checks': [{'name': name, 'id': i, 'conclusion': 'success'} for i, name in enumerate(evidence.REQUIRED_CI, 1)]}
        self.record = self.combine()

    def combine(self, **changes):
        values = {'archive': self.archive, 'server_archive': self.server, 'source': self.source, 'receipts': {'amd64': self.receipt}, **changes}
        return worker.combine(version=VERSION, revision=REVISION, **values)

    def check(self, record, archive=None, server=None):
        worker.validate(record, archive or self.archive, server or self.server, VERSION, REVISION)

    def test_record_names_only_what_was_certified(self):
        self.check(self.record)
        self.assertEqual(self.record['image'], 'docker.io/iokaio/munarium-compute')
        self.assertEqual(set(self.record['platforms']), {'amd64'})
        self.assertNotIn('arm64', json.dumps(self.record))
        self.assertIn('compute', {item['name'] for item in self.record['source_ci']['checks']})

    def test_each_changed_or_missing_field_is_refused(self):
        def change(path, value):
            record = copy.deepcopy(self.record)
            target = record
            for key in path[:-1]:
                target = target[key]
            if value is None:
                del target[path[-1]]
            else:
                target[path[-1]] = value
            return record
        receipt = ('platforms', 'amd64')
        cases = [
            (('image',), 'docker.io/iokaio/munarium'), (('image',), None), (('version',), '1.7.1'), (('revision',), 'b' * 40),
            (('index_digest',), 'sha256:' + 'b' * 64), (('archive_sha256',), 'sha256:' + 'b' * 64),
            (('source_ci',), None), (('source_ci', 'checks', 0, 'conclusion'), 'failure'), (('source_ci', 'checks', 0), None),
            (('server',), None), (('server', 'code_mode'), False), (('server', 'index_digest'), 'sha256:' + 'b' * 64),
            (('platforms', 'arm64'), self.receipt), (receipt, None), ((*receipt, 'stage'), 'pulled'),
            ((*receipt, 'index_digest'), 'sha256:' + 'b' * 64), ((*receipt, 'manifest_digest'), 'sha256:' + 'b' * 64),
            ((*receipt, 'checks', 'extra'), True), ((*receipt, 'exceptions'), None), ((*receipt, 'exceptions'), 'none'),
            ((*receipt, 'exceptions', 0, 'last_day'), None), ((*receipt, 'exceptions', 0, 'last_day'), '2028-03-31'),
            ((*receipt, 'exceptions', 0, 'finding'), 'CVE-2026-136270'), ((*receipt, 'exceptions', 0, 'image'), 'docker.io/iokaio/munarium'),
            *(((*receipt, 'checks', name), value) for name in worker.CHECKS for value in (False, None)),
        ]
        for path, value in cases:
            with self.subTest(path=path, value=value), self.assertRaises((ValueError, KeyError)):
                self.check(change(path, value))

    def test_scan_accepts_only_the_approved_finding(self):
        image = 'cert:candidate'
        self.assertEqual(worker.accepted(scan_report(image), image), [])
        approved = worker.accepted(scan_report(image, finding(), finding()), image)
        self.assertEqual(approved, list(worker.EXCEPTIONS))
        self.assertEqual((approved[0]['image'], approved[0]['approved'], approved[0]['last_day']), ('docker.io/iokaio/munarium-compute', '2027-01-01', '2027-03-31'))
        refused = {
            'another finding': scan_report(image, finding(), finding(VulnerabilityID='CVE-2026-136270')),
            'another package': scan_report(image, finding(PkgName='libc-bin')),
            'another version': scan_report(image, finding(InstalledVersion='2.36-9+deb12u14')),
            'a corrected package': scan_report(image, finding(FixedVersion='2.36-9+deb12u16')),
            'a secret': scan_report(image, finding(), Secrets=[{'RuleID': 'fixture'}]),
            'not a Debian package': scan_report(image, finding(), Class='lang-pkgs'),
            'another image': scan_report('other:candidate', finding()),
            'no packages': scan_report(image, Packages=[]),
            'packages without libc6': scan_report(image, Packages=[{'Name': 'libgcc-s1'}, {'Name': 'base-files'}]),
            'an Ubuntu report': scan_report(image, Type='ubuntu'),
            'no results': {'ArtifactName': image, 'Results': None},
        }
        for name, report in refused.items():
            with self.subTest(name), self.assertRaises(ValueError):
                worker.accepted(report, image)
        with patch.object(worker, 'IMAGE', 'docker.io/iokaio/munarium'), self.assertRaisesRegex(ValueError, 'another image'):
            worker.accepted(scan_report(image, finding()), image)

    def test_scan_exception_ends(self):
        report = scan_report('cert:candidate', finding())
        for day, valid in (('2026-12-31', False), ('2027-01-01', True), ('2027-03-31', True), ('2027-04-01', False)):
            for attempt in (lambda: worker.accepted(report, 'cert:candidate'), lambda: self.check(self.record)):
                with self.subTest(day=day), on(day):
                    if valid:
                        attempt()
                    else:
                        with self.assertRaisesRegex(ValueError, 'not valid today'):
                            attempt()
        for field in worker.EXCEPTION_FIELDS - {'finding', 'package', 'version'}:
            for broken in ({**worker.EXCEPTIONS[0], field: ''}, {k: v for k, v in worker.EXCEPTIONS[0].items() if k != field}):
                with self.subTest(field=field), patch.object(worker, 'EXCEPTIONS', (broken,)), self.assertRaisesRegex(ValueError, 'incomplete'):
                    worker.accepted(report, 'cert:candidate')

    def test_server_without_code_mode_is_refused(self):
        plain = image_archive(self.root / 'plain.tar', ('amd64', 'arm64'), '/munarium-server', b'server')
        for attempt in (lambda: self.combine(server_archive=plain), lambda: self.check(self.record, server=plain)):
            with self.assertRaisesRegex(ValueError, 'built without Code Mode'):
                attempt()
        other = image_archive(self.root / 'other.tar', ('amd64', 'arm64'), '/munarium-server', b'other' + worker.CODE_MODE)
        with self.assertRaisesRegex(ValueError, 'another Server'):
            self.check(self.record, server=other)
        # One platform with Code Mode does not speak for the other.
        with patch.object(worker, 'CODE_MODE', worker.CODE_MODE + b'amd64'), self.assertRaisesRegex(ValueError, 'arm64: this Server was built without'):
            self.combine()

    def test_archive_must_be_the_amd64_worker(self):
        for name, platforms, entrypoint, version in (
                ('both', ('amd64', 'arm64'), '/worker', VERSION), ('arm64', ('arm64',), '/worker', VERSION),
                ('server', ('amd64',), '/munarium-server', VERSION), ('version', ('amd64',), '/worker', '1.6.0')):
            path = image_archive(self.root / f'{name}.tar', platforms, entrypoint, b'x', version)
            with self.subTest(name=name):
                with self.assertRaises(ValueError):
                    worker.assemble([path], self.root / f'{name}-out.tar', VERSION, REVISION, worker.PLATFORMS, worker.ENTRYPOINT)
                with self.assertRaises(ValueError):
                    self.check(self.record, archive=path)
        with self.assertRaises(ValueError):
            evidence.audit_archive(self.archive, VERSION, REVISION)

    def test_worker_and_chart_must_have_the_release_version(self):
        files = {'server/compute/Cargo.toml': '[workspace.package]\nversion = "1.7.0"\n', 'server/deploy/helm/munarium/Chart.yaml': 'version: 1.0.0\nappVersion: "1.7.0"\n'}

        def check(changed):
            def show(*args, **_):
                self.assertEqual(args[:2], ('git', 'show'))
                revision, path = args[2].split(':')
                self.assertEqual(revision, REVISION)
                return subprocess.CompletedProcess(args, 0, {**files, **changed}[path])
            with patch.object(worker, 'run', show):
                worker.check_source(VERSION, REVISION)
        check({})
        for path, text in files.items():
            for other in ('1.6.0', '1.7.1'):
                with self.subTest(path=path, other=other), self.assertRaises(ValueError):
                    check({path: text.replace('1.7.0', other)})
        with self.assertRaises(ValueError):
            check({'server/deploy/helm/munarium/Chart.yaml': 'version: 1.7.0\n'})

    def test_certification_needs_every_step_and_removes_the_image(self):
        config = json.loads(self.blob(json.loads(self.blob(self.receipt['manifest_digest']))['config']['digest']))
        self.assertEqual(config['config']['Entrypoint'], ['/worker'])
        image_id = json.loads(self.blob(self.receipt['manifest_digest']))['config']['digest']
        for failing, pulled in (('none', False), ('none', True), ('skopeo', False), ('pull', True), ('inspect', False), ('vuln', False), ('finding', False), ('secret', False), ('image.sh', False), ('rm', False)):
            commands = []

            def run(*args, **_):
                commands.append(args)
                text = ' '.join(args)
                if 'inspect' in args:
                    return subprocess.CompletedProcess(args, 0, 'sha256:other' if failing == 'inspect' else image_id)
                if failing in ('skopeo', 'pull', 'vuln', 'secret', 'image.sh') and failing in text:
                    raise subprocess.CalledProcessError(1, args)
                if 'vuln' in args:
                    other = [finding(VulnerabilityID='CVE-2026-136270')] if failing == 'finding' else []
                    Path(args[args.index('--output') + 1]).write_text(json.dumps(scan_report(args[-1], finding(), *other)), encoding='utf-8')
                if 'secret' in args:
                    self.assertEqual(args[args.index('--exit-code') + 1], '1')
                return subprocess.CompletedProcess(args, 0, '')

            def remove(args, **_):
                commands.append(tuple(args))
                return subprocess.CompletedProcess(args, 1 if failing == 'rm' else 0)
            output = self.root / f'{failing}-{pulled}.json'
            with self.subTest(failing=failing, pulled=pulled), patch.object(worker, 'run', run), patch.object(worker.subprocess, 'run', remove), \
                    patch.object(worker.platform, 'machine', return_value='x86_64'), patch.object(worker.scanner, 'install'), \
                    patch.object(worker, 'extracted_layout', side_effect=lambda *_: nullcontext('layout')):
                def certify():
                    worker.certify(self.archive, 'amd64', VERSION, REVISION, output, Path('source'), pulled)
                if failing == 'none':
                    certify()
                    receipt = json.loads(output.read_text(encoding='utf-8'))
                    self.assertEqual(receipt, {**self.receipt, 'stage': 'pulled' if pulled else 'local'})
                    self.assertIn('CVE-2026-146838', output.with_name(output.stem + '-vulnerabilities.json').read_text(encoding='utf-8'))
                    self.assertEqual(pulled, ('docker', 'pull', '--platform', 'linux/amd64', worker.IMAGE + '@' + self.index) in commands)
                    with self.assertRaisesRegex(ValueError, 'already exists'):
                        certify()
                else:
                    with self.assertRaises((ValueError, subprocess.CalledProcessError)):
                        certify()
                    self.assertFalse(output.exists())
                self.assertIn(('docker', 'image', 'rm'), [command[:3] for command in commands])
        with patch.object(worker.platform, 'machine', return_value='aarch64'), self.assertRaisesRegex(ValueError, 'runner architecture'):
            worker.certify(self.archive, 'amd64', VERSION, REVISION, self.root / 'arm.json', Path('source'))

    def blob(self, digest):
        with tarfile.open(self.archive) as tar:
            return tar.extractfile('blobs/sha256/' + digest[7:]).read()

    def test_tags_go_to_the_repository_of_the_worker(self):
        commands = []

        def regctl(args, **_):
            commands.append(args[1:])
            return subprocess.CompletedProcess(args, 0, 'sha256:' + 'b' * 64 if 'digest' in args else '')
        with patch.object(subprocess, 'run', regctl):
            registry = worker.WorkerRegistry('regctl')
            worker.publish(registry, 'a.tar', VERSION, REVISION, '1', 'sha256:' + 'b' * 64)
        self.assertIn(['image', 'import', 'docker.io/iokaio/munarium-compute:1.7.0-rc.1', 'a.tar'], commands)
        fake = FakeRegistry()
        fake.image = worker.IMAGE
        fake.entries = {'1.7.0-rc.1': fake.digest_value, 'sha-' + REVISION: fake.digest_value}
        self.assertEqual(worker.promote(fake, VERSION, REVISION, '1', fake.digest_value), {})
        self.assertEqual(set(fake.entries), {'1.7.0-rc.1', 'sha-' + REVISION, '1.7.0', '1.7', 'latest'})

    def test_only_a_first_release_may_find_no_tags(self):
        def registry(stderr, first):
            with patch.object(subprocess, 'run', side_effect=subprocess.CalledProcessError(1, 'regctl', stderr=stderr)):
                return worker.WorkerRegistry('regctl', first).tags()
        missing = 'failed to list tags: request failed: not found [http 404]: {"code":"NAME_UNKNOWN"}'
        self.assertEqual(registry(missing, True), set())
        for stderr, first in ((missing, False), ('unauthorized [http 401]', True), ('server error [http 500]', True), (None, True)):
            with self.subTest(stderr=stderr, first=first), self.assertRaisesRegex(ValueError, 'public repository'):
                registry(stderr, first)

    def run_main(self, mode, *args):
        command = ['worker.py', mode, '--version', VERSION, '--revision', REVISION, *map(str, args)]
        with patch.object(sys, 'argv', command), patch('sys.stderr', io.StringIO()) as errors, patch('sys.stdout', io.StringIO()) as output:
            return worker.main(), output.getvalue() + errors.getvalue()

    def test_publishing_modes_verify_record_source_and_signature_first(self):
        record, pulled = self.root / 'record.json', self.root / 'pulled.json'
        record.write_text(json.dumps(self.record), encoding='utf-8')
        pulled.write_text(json.dumps({**self.receipt, 'stage': 'pulled'}), encoding='utf-8')
        common = ('--archive', self.archive, '--server-archive', self.server, '--evidence', record)
        self.assertEqual(self.run_main('verify', *common), (0, self.index + '\n'))
        release = (*common, '--regctl', 'regctl', '--candidate', '1', '--amd64', pulled, '--output', self.root / 'result.json')
        steps = {'candidate': ('tag_on_main', 'get_checks', 'publish'), 'tag-signed': ('tag_on_main', 'get_checks', 'verify_signature', 'tag_signed'),
                 'promote': ('tag_on_main', 'get_checks', 'verify_signature', 'promote')}
        names = {name for step in steps.values() for name in step}
        for mode, expected in steps.items():
            for failing in (None, *expected[:-1]):
                called = []

                def record_call(name):
                    def call(*_):
                        called.append(name)
                        if name == failing:
                            raise ValueError(name)
                        return {}
                    return call
                with self.subTest(mode=mode, failing=failing), patch.multiple(worker, **{name: record_call(name) for name in names}):
                    code, _ = self.run_main(mode, *release)
                    self.assertEqual(code, 0 if failing is None else 1)
                    self.assertEqual(tuple(called), expected if failing is None else expected[:expected.index(failing) + 1])
        pulled.write_text(json.dumps(self.receipt), encoding='utf-8')
        with patch.multiple(worker, **{name: lambda *_: {} for name in names}):
            code, text = self.run_main('promote', *release)
            self.assertEqual((code, 'pulled identity' in text), (1, True))
            record.write_text(json.dumps({**self.record, 'image': 'docker.io/iokaio/munarium'}), encoding='utf-8')
            for mode in ('verify', *steps):
                self.assertEqual(self.run_main(mode, *release)[0], 1, mode)


if __name__ == '__main__':
    unittest.main()
