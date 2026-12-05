# SPDX-License-Identifier: Apache-2.0
"""Rehearse a synthetic 1.5.0 backup, upgrade, and compatible restore."""
import argparse
import hashlib
import json
import platform
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

from evidence import BASELINE, UPGRADE_CHECKS, audit_archive, require
from oci_layout import extracted_layout

PG = 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b'


def docker(*args, binary=False):
    result = subprocess.run(['docker', *args], check=True, capture_output=True, text=not binary)
    return result.stdout if binary else result.stdout.strip()


def request(base, path, body=None, *, management=False, key=None, method=None, expected=200):
    headers = {'Authorization': 'Bearer ' + ('fixture-admin' if management else 'fixture-writer'), 'X-Munarium-Uid': 'fixture'}
    payload = None
    if body is not None:
        payload = json.dumps(body).encode()
        headers['Content-Type'] = 'application/json'
        headers['Idempotency-Key'] = key or uuid.uuid4().hex
    req = urllib.request.Request(base + path, data=payload, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=30) as response:
            status, raw = response.status, response.read()
    except urllib.error.HTTPError as error:
        status, raw = error.code, error.read()
    require(status == expected, f'{path}: expected {expected}, received {status}')
    return json.loads(raw) if raw else None


def verify_active(call, profile_version, replay, source_id):
    findings = call(f'/v1/versions/{profile_version}/findings?rule_id=governance.policy-revision')
    require(any(x.get('finding', {}).get('rule_id') == 'governance.policy-revision' for x in findings.get('findings', [])), 'governance receipt missing')
    require(call('/v1/versions', {'metadata': {'fixture': True}}, key='replay') == replay, 'completed replay changed')
    problem = call('/v1/versions', {'parent_version_id': 'missing-parent'}, key='failure', expected=409)
    require(problem.get('type', '').endswith('command-unresolved'), 'failed handler was replayed')
    records = call('/v1/source-retention', management=True).get('records', [])
    require(any(item.get('path') == 'fictional/held.txt' and item.get('hold') and item.get('denied') for item in records), 'source policy missing')
    denied = call('/v1/sources/' + source_id, expected=410)
    require(denied.get('type', '').endswith('source-denied'), 'denied source remains readable')


def rehearse(archive, version, revision, output):
    require(not output.exists(), 'upgrade receipt already exists')
    require(platform.machine() == 'x86_64', 'upgrade rehearsal requires native amd64')
    require(BASELINE.endswith('2444c8454898705bb11fed085157896c988d8debfc0e5adf0f5a06319a16d8c2'), 'baseline not reviewed')
    index, manifests = audit_archive(archive, version, revision)
    prefix = 'munarium-upgrade-' + uuid.uuid4().hex[:16]
    pg = prefix + '-db'
    candidate = prefix + ':candidate'
    containers = []
    network = False
    checks = {}
    image_loaded = False
    def launch(name, image, expected_version):
        docker('run', '-d', '--name', name, '--network', prefix, '-p', '127.0.0.1::8080',
               '-e', 'MUNARIUM_STORE=postgres', '-e', 'MUNARIUM_SOURCE_STORE=pg',
               '-e', 'MUNARIUM_AUTH_MODE=static', '-e', 'MUNARIUM_STATIC_TOKENS=fixture-writer:fixture:rw,fixture-admin:fixture:mgmt',
               '-e', f'MUNARIUM_DATABASE_URL=postgres://fixture:fixture-local@{pg}:5432/fixture', image)
        containers.append(name)
        addr = docker('port', name, '8080/tcp').splitlines()[0]
        base = 'http://' + addr
        for _ in range(120):
            try:
                with urllib.request.urlopen(base + '/version', timeout=2) as response:
                    if json.load(response).get('version') == expected_version:
                        return base
            except OSError:
                time.sleep(1)
        raise ValueError('server failed to start at the expected version')
    def backup(name):
        docker('exec', pg, 'pg_dump', '-U', 'fixture', '-Fc', '-f', '/tmp/' + name, 'fixture')
        payload = docker('exec', pg, 'cat', '/tmp/' + name, binary=True)
        require(bool(payload), 'empty backup')
        return hashlib.sha256(payload).hexdigest()
    def restore(name):
        docker('exec', pg, 'dropdb', '-U', 'fixture', '--force', 'fixture')
        docker('exec', pg, 'createdb', '-U', 'fixture', 'fixture')
        docker('exec', pg, 'pg_restore', '-U', 'fixture', '-d', 'fixture', '--exit-on-error', '/tmp/' + name)
    def marker(base, version_id):
        facts = request(base, f'/v1/versions/{version_id}/facts')['facts']
        require(any(x.get('subject') == 'fixture' and x.get('key') == 'marker' and x.get('value') == 'before-upgrade' for x in facts), 'baseline data missing')
    try:
        with extracted_layout(archive, index) as layout, tempfile.TemporaryDirectory(prefix=prefix + '-docker-') as docker_dir:
            docker_archive = Path(docker_dir) / 'image.tar'
            subprocess.run(['skopeo', '--override-os', 'linux', '--override-arch', 'amd64', 'copy', 'oci:' + str(layout) + ':candidate', 'docker-archive:' + str(docker_archive) + ':' + candidate], check=True)
            subprocess.run(['docker', 'load', '--input', str(docker_archive)], check=True)
        image_loaded = True
        with tarfile.open(archive, 'r:*') as tar:
            manifest = json.load(tar.extractfile('blobs/sha256/' + manifests['amd64'][7:]))
        require(docker('image', 'inspect', '--format', '{{.Id}}', candidate) == manifest['config']['digest'], 'loaded image identity mismatch')
        docker('network', 'create', prefix)
        network = True
        docker('run', '-d', '--name', pg, '--network', prefix, '-e', 'POSTGRES_USER=fixture', '-e', 'POSTGRES_PASSWORD=fixture-local', '-e', 'POSTGRES_DB=fixture', PG)
        containers.append(pg)
        for _ in range(60):
            if subprocess.run(['docker', 'exec', pg, 'pg_isready', '-U', 'fixture'], capture_output=True).returncode == 0:
                break
            time.sleep(1)
        else:
            raise ValueError('database not ready')
        docker('pull', BASELINE)
        old = prefix + '-old'
        base = launch(old, BASELINE, '1.5.0')
        version_id = request(base, '/v1/versions', {})['version_id']
        request(base, f'/v1/versions/{version_id}/claims', {'claim_type': 'fact', 'subject': 'fixture', 'key': 'marker', 'value': 'before-upgrade'})
        docker('stop', old)
        pre_hash = backup('pre.dump')
        checks['pre-upgrade-backup'] = True
        current = prefix + '-new'
        base = launch(current, candidate, version)
        marker(base, version_id)
        checks['upgrade-preservation'] = True
        docker('stop', current)
        restore('pre.dump')
        previous = prefix + '-restored-old'
        marker(launch(previous, BASELINE, '1.5.0'), version_id)
        checks['previous-release-restore'] = True
        docker('stop', previous)
        active = prefix + '-active'
        base = launch(active, candidate, version)
        policy = {'schema_version': 1, 'values': [{'subject': 'file', 'key': 'path', 'comparison': 'exact-string-v1'}]}
        profile = request(base, '/v1/versions', {'metadata': {'governance_policy': policy}})['version_id']
        request(base, f'/v1/versions/{profile}/claims', {'claim_type': 'fact', 'subject': 'file', 'key': 'path', 'value': '/fixture'})
        findings = request(base, f'/v1/versions/{profile}/findings?rule_id=governance.policy-revision')['findings']
        require(any(x.get('finding', {}).get('rule_id') == 'governance.policy-revision' for x in findings), 'governance receipt missing')
        checks['governance-receipt'] = True
        request(base, '/v1/command-recovery', {'mode': 'guarded-v1'}, management=True)
        replay = request(base, '/v1/versions', {'metadata': {'fixture': True}}, key='replay')
        require(request(base, '/v1/versions', {'metadata': {'fixture': True}}, key='replay') == replay, 'guarded replay mismatch')
        checks['completed-replay'] = True
        request(base, '/v1/versions', {'parent_version_id': 'missing-parent'}, key='failure', expected=404)
        problem = request(base, '/v1/versions', {'parent_version_id': 'missing-parent'}, key='failure', expected=409)
        require(problem.get('type', '').endswith('command-unresolved'), 'handler failure did not remain unresolved')
        checks['unresolved-handler'] = True
        payload = b'Fictional retained source.'
        upload = urllib.request.Request(base + '/v1/sources', data=payload, method='PUT', headers={'Authorization': 'Bearer fixture-writer', 'X-Munarium-Uid': 'fixture', 'X-Filename': 'fictional/held.txt', 'Content-Type': 'text/plain', 'X-Content-Sha256': hashlib.sha256(payload).hexdigest()})
        with urllib.request.urlopen(upload, timeout=30) as response:
            source_id = json.load(response)['source_id']
        held = request(base, '/v1/source-retention', {'path': 'fictional/held.txt', 'action': 'hold'}, management=True)
        require(held.get('hold') is True, 'source hold failed')
        checks['source-hold'] = True
        denied = request(base, '/v1/source-retention', {'path': 'fictional/held.txt', 'action': 'deny'}, management=True)
        require(denied.get('hold') is True and denied.get('denied') is True, 'source denial failed')
        problem = request(base, '/v1/sources/' + source_id, expected=410)
        require(problem.get('type', '').endswith('source-denied'), 'denied source remains readable')
        checks['source-denial'] = True
        docker('stop', active)
        reopened = prefix + '-reopened'
        base = launch(reopened, candidate, version)
        verify_active(lambda path, body=None, **kw: request(base, path, body, **kw), profile, replay, source_id)
        marker(base, version_id)
        checks['process-reopen'] = True
        docker('stop', reopened)
        active_hash = backup('active.dump')
        restore('active.dump')
        restored = prefix + '-restored-new'
        base = launch(restored, candidate, version)
        verify_active(lambda path, body=None, **kw: request(base, path, body, **kw), profile, replay, source_id)
        marker(base, version_id)
        checks['compatible-restore'] = True
        require(set(checks) == UPGRADE_CHECKS and all(checks.values()), 'upgrade coverage incomplete')
        receipt = {'revision': revision, 'index_digest': index, 'baseline': BASELINE, 'backup_sha256': pre_hash, 'activated_backup_sha256': active_hash, 'checks': checks}
    finally:
        cleanup = [subprocess.run(['docker', 'rm', '-f', name], capture_output=True).returncode for name in reversed(containers)]
        if network:
            cleanup.append(subprocess.run(['docker', 'network', 'rm', prefix], capture_output=True).returncode)
        removed = subprocess.run(['docker', 'image', 'rm', candidate], capture_output=True, check=False)
        if image_loaded:
            cleanup.append(removed.returncode)
        require(not any(cleanup), 'failed to clean up disposable upgrade resources')
    output.write_text(json.dumps(receipt, indent=2) + '\n', encoding='utf-8')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    try:
        rehearse(args.archive, args.version, args.revision, args.output)
    except (ValueError, OSError, subprocess.CalledProcessError, KeyError) as error:
        print(f'upgrade rehearsal failed: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
