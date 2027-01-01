# SPDX-License-Identifier: Apache-2.0
"""Certify and publish the Code Mode worker with the Server image it belongs to.

Every mode that reads the worker's record compares it with the worker archive
and the Server archive of the same candidate. A Server that was built without
Code Mode has no use for a worker, so its candidate is refused.
"""
import argparse
import json
import platform
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import uuid
from datetime import date, datetime, timezone
from pathlib import Path

import scanner
from assemble import assemble
from certify import native_arch, run
from evidence import audit_archive, hash_file, require, tag_on_main, validate_candidate
from oci_layout import extracted_layout
from registry import IDENTITY, ISSUER, Registry, check_pulled, check_targets, promote, publish, tag_signed
from source import get_checks

IMAGE = 'docker.io/iokaio/munarium-compute'
# ARM64 needs a native build and certification of its own before it is added here.
PLATFORMS = ('amd64',)
ENTRYPOINT = '/worker'
CHECKS = frozenset({'oci-audit', 'vulnerabilities', 'secrets', 'image-check'})
# The path of the call that runs a program. Only the feature code-mode links it.
CODE_MODE = b'/munarium.compute.v2.Queue/Transfer'
# Findings of the vulnerability scan that the maintainer accepts for this image,
# each through its last day (UTC). Anything that differs stops the release, and so
# does a corrected package. Never extend a date or change a version without the
# maintainer's decision. The release's record lists each exception it used.
EXCEPTIONS = ({
    'finding': 'CVE-2026-146838', 'package': 'libc6', 'version': '2.36-9+deb12u15', 'image': IMAGE,
    'reason': 'Debian 12 has no corrected package. The defect needs a locale with the character set CP1255. The image has the file of this character set, but no locale.',
    'approved_by': 'maintainer', 'approved': '2027-01-01', 'last_day': '2027-03-31',
},)
EXCEPTION_FIELDS = frozenset(EXCEPTIONS[0])


class WorkerRegistry(Registry):
    image = IMAGE

    def __init__(self, binary, first=False):
        super().__init__(binary)
        self.first = first

    def tags(self):
        try:
            return super().tags()
        except subprocess.CalledProcessError as error:
            # An existing repository without an image has no tag list yet.
            if self.first and 'not found [http 404]' in str(error.stderr):
                return set()
            raise ValueError(f'cannot list the tags of {IMAGE}. Does this public repository exist? {error.stderr}') from None


def check_source(version, revision):
    """Server's version is checked by source.py. The worker and the chart must equal it."""
    def read(path):
        return run('git', 'show', f'{revision}:{path}', capture_output=True).stdout
    worker = tomllib.loads(read('server/compute/Cargo.toml'))['workspace']['package']['version']
    require(worker == version, f'the source of the worker is {worker}, the release is {version}')
    lines = [line for line in read('server/deploy/helm/munarium/Chart.yaml').splitlines() if line.startswith('appVersion:')]
    require(lines == [f'appVersion: "{version}"'], f'the chart must name {version} as its app version')


def server_identity(archive, version, revision):
    """Audit the Server archive and require Code Mode in the binary of every platform."""
    index, manifests = audit_archive(archive, version, revision)
    with tarfile.open(archive, 'r:*') as tar:
        members = {m.name.removeprefix('./'): m for m in tar.getmembers()}
        def blob(digest):
            return tar.extractfile(members['blobs/sha256/' + digest[7:]])
        for arch, manifest in manifests.items():
            binaries = []
            for layer in json.load(blob(manifest))['layers']:
                with tarfile.open(fileobj=blob(layer['digest']), mode='r:*') as files:
                    binaries += [files.extractfile(m).read() for m in files if m.isfile() and m.name.removeprefix('./') == 'munarium-server']
            require(len(binaries) == 1, f'{arch}: expected one Server binary')
            require(CODE_MODE in binaries[0], f'{arch}: this Server was built without Code Mode, so its worker is not published')
    return {'index_digest': index, 'code_mode': True}


def in_force(exception):
    """Refuse an exception that is incomplete, made for another image or past its last day."""
    require(set(exception) == EXCEPTION_FIELDS and all(isinstance(value, str) and value for value in exception.values()), 'incomplete scan exception')
    require(exception['image'] == IMAGE, 'scan exception for another image')
    today = datetime.now(timezone.utc).date()
    require(date.fromisoformat(exception['approved']) <= today <= date.fromisoformat(exception['last_day']), f'scan exception for {exception["finding"]} is not valid today')


def accepted(report, image):
    """Return the exceptions that a vulnerability report needs. Refuse every other finding."""
    require(report.get('ArtifactName') == image, 'the scan report names another image')
    results = report.get('Results') or []
    packages = {item.get('Name') for result in results if result.get('Class') == 'os-pkgs' and result.get('Type') == 'debian' for item in result.get('Packages') or []}
    require({'libc6', 'libgcc-s1'} <= packages, 'the scan did not list the Debian packages of the worker')
    used = []
    for result in results:
        require(not result.get('Secrets'), 'the scan found a secret')
        for item in result.get('Vulnerabilities') or []:
            found = item.get('VulnerabilityID'), item.get('PkgName'), item.get('InstalledVersion')
            match = [e for e in EXCEPTIONS if (e.get('finding'), e.get('package'), e.get('version')) == found]
            require(len(match) == 1 and result.get('Class') == 'os-pkgs', 'the scan found ' + ' '.join(map(str, found)))
            require(not item.get('FixedVersion'), f'{found[0]} is corrected in {found[1]} {item.get("FixedVersion")}')
            in_force(match[0])
            if match[0] not in used:
                used.append(match[0])
    return used


def validate(evidence, archive, server_archive, version, revision):
    require(evidence.get('image') == IMAGE, 'worker repository mismatch')
    validate_candidate(evidence, archive, version, revision, CHECKS, PLATFORMS, ENTRYPOINT)
    for arch, item in evidence['platforms'].items():
        require(isinstance(item.get('exceptions'), list), f'{arch}: the record must list its scan exceptions')
        for exception in item['exceptions']:
            require(exception in EXCEPTIONS, f'{arch}: unknown scan exception')
            in_force(exception)
    require(evidence.get('server') == server_identity(server_archive, version, revision), 'the worker was certified with another Server')


def certify(archive, arch, version, revision, output, source_root, pulled=False):
    require(not output.exists(), 'certification receipt already exists')
    require(native_arch(platform.machine()) == arch, 'runner architecture mismatch')
    index, manifests = audit_archive(archive, version, revision, PLATFORMS, ENTRYPOINT)
    image = 'munarium-compute-cert-' + uuid.uuid4().hex[:16] + ':candidate'
    checks = {}
    loaded = False
    with tempfile.TemporaryDirectory(prefix='munarium-compute-cert-') as directory:
        tmp = Path(directory)
        tool = tmp / 'trivy'
        scanner.install(arch, tool)
        empty_ignore = tmp / 'empty.trivyignore'
        empty_ignore.write_text('', encoding='utf-8')
        try:
            if pulled:
                reference = IMAGE + '@' + index
                run('docker', 'pull', '--platform', 'linux/' + arch, reference)
                run('docker', 'tag', reference, image)
            else:
                docker_archive = tmp / 'image.tar'
                with extracted_layout(archive, index) as layout:
                    run('skopeo', '--override-os', 'linux', '--override-arch', arch, 'copy', f'oci:{layout}:candidate', f'docker-archive:{docker_archive}:{image}')
                run('docker', 'load', '--input', str(docker_archive))
            loaded = True
            with tarfile.open(archive, 'r:*') as tar:
                manifest = json.load(tar.extractfile('blobs/sha256/' + manifests[arch][7:]))
            image_id = run('docker', 'image', 'inspect', '--format', '{{.Id}}', image, capture_output=True).stdout.strip()
            require(image_id == manifest['config']['digest'], 'loaded image config differs from audited manifest')
            checks['oci-audit'] = True
            # The vulnerability report keeps every finding. accepted() decides about them.
            for check, kind, code in (('vulnerabilities', ('vuln', '--severity', 'HIGH,CRITICAL'), '0'), ('secrets', ('secret',), '1')):
                report = output.with_name(f'{output.stem}-{check}.json')
                run(str(tool), 'image', '--image-src', 'docker', '--scanners', *kind, '--exit-code', code, '--ignorefile', str(empty_ignore), '--format', 'json', '--output', str(report), image)
                if check == 'vulnerabilities':
                    exceptions = accepted(json.loads(report.read_text(encoding='utf-8')), image)
                checks[check] = True
            run('bash', str(source_root / 'server/compute/worker/tests/image.sh'), image)
            checks['image-check'] = True
            require(set(checks) == CHECKS, 'incomplete certification')
        finally:
            removed = subprocess.run(['docker', 'image', 'rm', image], check=False, capture_output=True)
            if loaded:
                require(removed.returncode == 0, 'failed to remove the certification image')
    receipt = {'revision': revision, 'index_digest': index, 'manifest_digest': manifests[arch], 'architecture': arch, 'stage': 'pulled' if pulled else 'local', 'checks': checks, 'exceptions': exceptions}
    output.write_text(json.dumps(receipt, indent=2) + '\n', encoding='utf-8')


def combine(archive, server_archive, version, revision, source, receipts):
    index, _ = audit_archive(archive, version, revision, PLATFORMS, ENTRYPOINT)
    result = {'image': IMAGE, 'version': version, 'revision': revision, 'index_digest': index,
              'archive_sha256': hash_file(archive), 'source_ci': source,
              'server': server_identity(server_archive, version, revision), 'platforms': receipts}
    validate(result, archive, server_archive, version, revision)
    return result


def verify_signature(digest):
    run('cosign', 'verify', '--certificate-identity', IDENTITY, '--certificate-oidc-issuer', ISSUER, IMAGE + '@' + digest, stdout=subprocess.DEVNULL)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('mode', choices=('plan', 'assemble', 'certify', 'combine', 'verify', 'candidate', 'tag-signed', 'promote'))
    for path in ('archive', 'server-archive', 'evidence', 'source', 'source-root', 'output', 'regctl'):
        parser.add_argument('--' + path, type=Path)
    for arch in PLATFORMS:
        parser.add_argument('--' + arch, type=Path, help='native archive, receipt or pulled receipt of this platform')
    parser.add_argument('--arch', choices=PLATFORMS)
    parser.add_argument('--pulled', action='store_true')
    parser.add_argument('--publish-run', action='store_true')
    parser.add_argument('--candidate')
    parser.add_argument('--digest')
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    args = parser.parse_args()
    release = args.version, args.revision

    def read(path):
        return json.loads(path.read_text(encoding='utf-8'))

    def needs(*names):
        for name in names:
            require(getattr(args, name) is not None, f'{args.mode} needs --' + name.replace('_', '-'))

    try:
        if args.mode == 'plan':
            needs('regctl', 'candidate')
            check_source(*release)
            check_targets(WorkerRegistry(args.regctl, first=True), *release, args.candidate, args.digest, args.publish_run)
            return 0
        needs('archive')
        if args.mode == 'certify':
            needs('arch', 'source_root', 'output')
            certify(args.archive, args.arch, *release, args.output, args.source_root, args.pulled)
            return 0
        if args.mode == 'assemble':
            needs(*PLATFORMS)
            assemble([getattr(args, arch) for arch in PLATFORMS], args.archive, *release, PLATFORMS, ENTRYPOINT)
            return 0
        needs('server_archive')
        if args.mode == 'combine':
            needs('source', 'output', *PLATFORMS)
            result = combine(args.archive, args.server_archive, *release, read(args.source), {arch: read(getattr(args, arch)) for arch in PLATFORMS})
            args.output.write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
            return 0
        needs('evidence')
        data = read(args.evidence)
        validate(data, args.archive, args.server_archive, *release)
        digest = data['index_digest']
        if args.mode == 'verify':
            print(digest)
            return 0
        needs('regctl', 'candidate')
        tag_on_main('v' + args.version, args.revision)
        get_checks(args.revision)
        registry = WorkerRegistry(args.regctl, first=args.mode == 'candidate')
        if args.mode == 'candidate':
            publish(registry, args.archive, *release, args.candidate, digest)
            return 0
        verify_signature(digest)
        if args.mode == 'tag-signed':
            tag_signed(registry, *release, args.candidate, digest)
            return 0
        needs('output', *PLATFORMS)
        check_pulled({arch: read(getattr(args, arch)) for arch in PLATFORMS}, data, CHECKS, PLATFORMS)
        previous = promote(registry, *release, args.candidate, digest)
        args.output.write_text(json.dumps({'image': IMAGE, 'version': args.version, 'revision': args.revision, 'index_digest': digest, 'previous_numeric_tags': previous}, indent=2) + '\n', encoding='utf-8')
    except (ValueError, OSError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        print(f'worker {args.mode} refused: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
