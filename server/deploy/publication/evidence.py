# SPDX-License-Identifier: Apache-2.0
"""Validate the release evidence and its exact OCI archive without registry access.

The producer must record independent results; this verifier cannot prove a test
was run. It requires named checks and binds every result to one archive and
source revision. Do not accept a failure, omission, or a substituted baseline.
"""
import argparse
import hashlib
import json
import re
import subprocess
import sys
import tarfile
from pathlib import Path

REQUIRED_CI = frozenset({'platform-authority', 'lint-test', 'compute', 'embedded-datastore', 'cargo-deny', 'terraform', 'compatibility', 'rust', 'python', 'dotnet', 'java', 'conformance (plaintext)', 'conformance (tls)', 'private material, licences and notices'})
FIRST_TARGET = '1.6.0'
BASELINE = 'docker.io/iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb'
PLATFORMS = ('amd64', 'arm64')
PLATFORM_CHECKS = frozenset({'oci-audit', 'readiness', 'version', 'rest-auth', 'grpc-auth', 'cli', 'persistence', 'vulnerabilities', 'secrets', 'ollama'})
UPGRADE_CHECKS = frozenset({
    'pre-upgrade-backup', 'previous-release-restore', 'upgrade-preservation',
    'governance-receipt', 'completed-replay', 'unresolved-handler', 'source-hold',
    'source-denial', 'process-reopen', 'compatible-restore',
    'legacy-1024-fixture-searchable-after-upgrade', 'semantic-768-fixture-searchable-after-upgrade',
    'legacy-1024-fixture-searchable-after-restore', 'semantic-768-fixture-searchable-after-restore',
    'migration-0092-applied', 'migration-0100-applied', 'migration-0101-applied',
    'migration-0102-applied', 'migration-0103-applied',
    'tls-default-refuses-plaintext', 'tls-opt-out-starts',
})
DIGEST = re.compile(r'^sha256:[0-9a-f]{64}$')
REVISION = re.compile(r'^[0-9a-f]{40}$')
VERSION = re.compile(r'^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$')


def require(condition, message):
    if not condition:
        raise ValueError(message)


def hash_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return 'sha256:' + digest.hexdigest()


def audit_archive(archive, version, revision, platforms=PLATFORMS, entrypoint='/munarium-server'):
    """Hash every referenced blob and validate exactly one runnable manifest for each platform."""
    with tarfile.open(archive, 'r:*') as tar:
        members = tar.getmembers()
        require(len({m.name for m in members}) == len(members), 'duplicate archive member')
        require(all(m.isfile() or m.isdir() for m in members), 'unsupported archive member')
        lookup = {m.name.removeprefix('./'): m for m in members if m.isfile()}
        require(len(lookup) == sum(m.isfile() for m in members), 'duplicate normalized archive member')
        require('index.json' in lookup, 'missing OCI index')
        def read(name):
            require(name in lookup, f'missing {name}')
            stream = tar.extractfile(lookup[name])
            require(stream is not None, f'unreadable {name}')
            return stream.read()
        require(json.loads(read('oci-layout')).get('imageLayoutVersion') == '1.0.0', 'invalid OCI layout')
        root = json.loads(read('index.json'))
        require(root.get('schemaVersion') == 2 and len(root.get('manifests', [])) == 1, 'OCI layout must reference one image index')
        found = {}
        attestations = {}
        def blob(desc):
            digest = desc.get('digest', '')
            require(DIGEST.fullmatch(digest) is not None, 'invalid blob digest')
            data = read('blobs/sha256/' + digest[7:])
            require(len(data) == desc.get('size') and 'sha256:' + hashlib.sha256(data).hexdigest() == digest, 'blob integrity mismatch')
            return data
        root_descriptor = root['manifests'][0]
        require(root_descriptor.get('mediaType') == 'application/vnd.oci.image.index.v1+json', 'layout reference is not an OCI image index')
        index_digest = root_descriptor['digest']
        index = json.loads(blob(root_descriptor))
        require(index.get('schemaVersion') == 2, 'invalid OCI index')
        for desc in index.get('manifests', []):
            platform = desc.get('platform', {})
            arch = platform.get('architecture')
            manifest = json.loads(blob(desc))
            if arch not in platforms or platform.get('os') != 'linux':
                annotations = desc.get('annotations', {})
                require(annotations.get('vnd.docker.reference.type') == 'attestation-manifest', 'unexpected index descriptor')
                subject = annotations.get('vnd.docker.reference.digest')
                require(DIGEST.fullmatch(str(subject)) is not None, 'invalid attestation subject')
                blob(manifest['config'])
                manifest_subject = manifest.get('subject')
                if manifest_subject is not None:
                    require(isinstance(manifest_subject, dict) and manifest_subject.get('digest') == subject, 'attestation manifest subject mismatch')
                    blob(manifest_subject)
                kinds = attestations.setdefault(subject, set())
                for layer in manifest.get('layers', []):
                    statement = json.loads(blob(layer))
                    predicate = layer.get('annotations', {}).get('in-toto.io/predicate-type')
                    require(predicate == statement.get('predicateType'), 'attestation predicate mismatch')
                    statement_subjects = statement.get('subject', [])
                    require(isinstance(statement_subjects, list), 'invalid attestation subjects')
                    if statement_subjects:
                        require(any(item.get('digest', {}).get('sha256') == subject[7:] for item in statement_subjects), 'attestation does not bind image manifest')
                    else:
                        require(manifest_subject is not None, 'attestation does not bind image manifest')
                    kinds.add(predicate)
                continue
            require(arch not in found, f'duplicate platform {arch}')
            config = json.loads(blob(manifest['config']))
            require(config.get('architecture') == arch and config.get('os') == 'linux', 'config platform mismatch')
            labels = config.get('config', {}).get('Labels', {})
            require(labels.get('org.opencontainers.image.revision') == revision and labels.get('org.opencontainers.image.version') == version, 'image labels mismatch')
            require(config.get('config', {}).get('User') in ('nonroot', '65532:65532'), 'image must run as nonroot')
            require(config.get('config', {}).get('Entrypoint') == [entrypoint], 'unexpected entrypoint')
            require(labels.get('org.opencontainers.image.source') == 'https://github.com/iokaio/munarium' and labels.get('org.opencontainers.image.licenses') == 'Apache-2.0', 'image source or licence mismatch')
            layers = manifest.get('layers')
            require(isinstance(layers, list) and bool(layers), 'image layers missing')
            for layer in layers:
                blob(layer)
            found[arch] = desc['digest']
        require(set(found) == set(platforms), 'archive lacks a required platform')
        require(set(attestations) == set(found.values()), 'attestation subjects mismatch')
        for subject in found.values():
            predicates = attestations[subject]
            require('https://spdx.dev/Document' in predicates and any(p in predicates for p in ('https://slsa.dev/provenance/v0.2', 'https://slsa.dev/provenance/v1')), 'SBOM or provenance missing')
        return index_digest, found


def validate_candidate(evidence, archive, version, revision, required, platforms=PLATFORMS, entrypoint='/munarium-server'):
    """Bind source CI and one receipt for each platform to this exact archive."""
    require(VERSION.fullmatch(version) is not None, 'invalid version')
    require(REVISION.fullmatch(revision) is not None, 'invalid revision')
    require(evidence.get('version') == version and evidence.get('revision') == revision, 'source identity mismatch')
    source = evidence.get('source_ci')
    require(isinstance(source, dict) and source.get('revision') == revision and source.get('version') == version, 'source CI identity mismatch')
    ci_checks = source.get('checks')
    require(isinstance(ci_checks, list) and len(ci_checks) == len(REQUIRED_CI), 'source CI incomplete')
    require(all(isinstance(item, dict) and item.get('conclusion') == 'success' and isinstance(item.get('id'), int) and item['id'] > 0 for item in ci_checks), 'source CI failed')
    require({item.get('name') for item in ci_checks} == REQUIRED_CI, 'source CI checks mismatch')
    require(evidence.get('archive_sha256') == hash_file(archive), 'archive digest mismatch')
    require(DIGEST.fullmatch(str(evidence.get('index_digest', ''))) is not None, 'invalid index digest')
    actual_index, actual_manifests = audit_archive(archive, version, revision, platforms, entrypoint)
    require(evidence['index_digest'] == actual_index, 'index digest mismatch')
    receipts = evidence.get('platforms')
    require(isinstance(receipts, dict) and set(receipts) == set(platforms), 'exactly the released platforms required')
    for name, item in receipts.items():
        require(isinstance(item, dict), f'{name}: invalid record')
        require(item.get('revision') == revision and item.get('index_digest') == evidence['index_digest'] and item.get('architecture') == name and item.get('stage') == 'local', f'{name}: identity mismatch')
        require(item.get('manifest_digest') == actual_manifests[name], f'{name}: manifest digest mismatch')
        checks = item.get('checks')
        require(isinstance(checks, dict) and set(checks) == required, f'{name}: incomplete checks')
        require(all(value is True for value in checks.values()), f'{name}: failed check')


def validate(evidence, archive, version, revision):
    require(version == FIRST_TARGET, 'version is not the reviewed target')
    require(evidence.get('baseline') == BASELINE, 'wrong upgrade baseline')
    validate_candidate(evidence, archive, version, revision, PLATFORM_CHECKS)
    upgrade = evidence.get('upgrade')
    require(isinstance(upgrade, dict) and upgrade.get('baseline') == BASELINE, 'upgrade baseline mismatch')
    require(upgrade.get('revision') == revision and upgrade.get('index_digest') == evidence['index_digest'], 'upgrade identity mismatch')
    checks = upgrade.get('checks')
    require(isinstance(checks, dict) and set(checks) == UPGRADE_CHECKS, 'incomplete upgrade checks')
    require(all(value is True for value in checks.values()), 'failed upgrade check')


def tag_on_main(tag, revision):
    require(re.fullmatch(r'v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)', tag) is not None, 'invalid tag')
    def git(*args):
        return subprocess.run(['git', *args], check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True).stdout.strip()
    require(git('cat-file', '-t', f'refs/tags/{tag}') == 'tag', 'tag must be annotated')
    require(git('rev-parse', f'refs/tags/{tag}^{{commit}}') == revision, 'tag revision mismatch')
    subprocess.run(['git', 'merge-base', '--is-ancestor', revision, 'refs/remotes/origin/main'], check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--check-tag', action='store_true')
    args = parser.parse_args()
    try:
        validate(json.loads(args.evidence.read_text(encoding='utf-8')), args.archive, args.version, args.revision)
        if args.check_tag:
            tag_on_main('v' + args.version, args.revision)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f'evidence rejected: {error}', file=sys.stderr)
        return 1
    print('release evidence verified')
    return 0


if __name__ == '__main__':
    sys.exit(main())
