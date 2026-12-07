# SPDX-License-Identifier: Apache-2.0
"""Rehearse a synthetic 1.5.1 backup, upgrade, and compatible restore."""
import argparse
import hashlib
import json
import platform
import re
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

PYTHON = 'python:3.12-alpine@sha256:c5ba3deef00c7758561a0f03c26f44f10589263d40e732b8748e0d1f38f6dd89'
PG = 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b'


def docker(*args, binary=False):
    result = subprocess.run(['docker', *args], check=True, capture_output=True, text=not binary)
    return result.stdout if binary else result.stdout.strip()


def cleanup_resources(containers, prefix, network, candidate, image_loaded):
    """Remove owned resources; preserve an exception already being handled."""
    failures = []
    def remove(args, label, *, missing_message=None):
        try:
            result = subprocess.run(args, capture_output=True, text=True, check=False)
            if result.returncode and not (missing_message and missing_message in result.stderr):
                failures.append(label)
        except OSError:
            failures.append(label)
    for name in reversed(containers):
        remove(['docker', 'rm', '-f', name], 'container', missing_message='No such container')
    if network:
        remove(['docker', 'network', 'rm', prefix], 'network')
    if image_loaded:
        remove(['docker', 'image', 'rm', candidate], 'image', missing_message='No such image')
    if failures:
        if sys.exc_info()[0] is not None:
            print('failed to clean up disposable upgrade resources: ' + ', '.join(failures), file=sys.stderr)
        else:
            raise ValueError('failed to clean up disposable upgrade resources: ' + ', '.join(failures))


def published_loopback_port(name):
    for _ in range(60):
        result = subprocess.run(['docker', 'port', name, '8080/tcp'], capture_output=True, text=True)
        address = result.stdout.strip()
        if result.returncode == 0 and re.fullmatch(r'127\.0\.0\.1:[0-9]+', address):
            return address
        time.sleep(1)
    raise ValueError('server loopback port not available')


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


def verify_semantic_search(base, collection, dims):
    result = request(base, '/v1/search', {'query': 'distinct question',
                     'filter': {'collections': [collection]}, 'disclose_execution': True})
    binding = request(base, f'/v1/collections/{collection}/inference', management=True)
    require(binding.get('semantic_index_id') and result.get('envelope', {}).get('index_version') == binding['semantic_index_id'], 'semantic search index mismatch')
    fingerprint = result.get('envelope', {}).get('provider_fingerprint') or ''
    require(fingerprint.startswith('endpoint/sem-') and fingerprint.endswith('/' + str(dims)), 'semantic search fingerprint mismatch')
    require(any(hit.get('text') == 'semantic upgrade fixture' and hit.get('vector_distance') is not None
                for hit in result.get('hits', [])), 'semantic search fixture hit missing')


def rehearse(archive, version, revision, output):
    require(not output.exists(), 'upgrade receipt already exists')
    require(platform.machine() == 'x86_64', 'upgrade rehearsal requires native amd64')
    require(BASELINE.endswith('e020a0927f19833af235ecc897583cb23637a8c48fddbbc47cf8b730fdd245dc'), 'baseline not reviewed')
    index, manifests = audit_archive(archive, version, revision)
    prefix = 'munarium-upgrade-' + uuid.uuid4().hex[:16]
    pg = prefix + '-db'
    candidate = prefix + ':candidate'
    containers = []
    network = False
    checks = {}
    image_loaded = False
    def launch(name, image, expected_version):
        docker('run', '-d', '--rm', '--name', name, '--network', prefix, '-p', '127.0.0.1::8080',
               '-e', 'MUNARIUM_STORE=postgres', '-e', 'MUNARIUM_SOURCE_STORE=pg',
               '-e', 'MUNARIUM_INFERENCE=enabled', '-e', 'MUNARIUM_DATASTORE_BUILDER=enabled',
               '-e', 'MUNARIUM_AUTH_MODE=static', '-e', 'MUNARIUM_STATIC_TOKENS=fixture-writer:fixture:rw,fixture-admin:fixture:mgmt',
               '-e', f'MUNARIUM_DATABASE_URL=postgres://fixture:fixture-local@{pg}:5432/fixture', image)
        containers.append(name)
        addr = published_loopback_port(name)
        base = 'http://' + addr
        for _ in range(120):
            try:
                with urllib.request.urlopen(base + '/version', timeout=2) as response:
                    if json.load(response).get('version') == expected_version:
                        return base
            except OSError:
                time.sleep(1)
        raise ValueError('server failed to start at the expected version')
    def stop_container(name):
        docker('stop', name)
        containers.remove(name)
    def backup(name):
        docker('exec', pg, 'pg_dump', '-U', 'fixture', '-Fc', '-f', '/tmp/' + name, 'fixture')
        payload = docker('exec', pg, 'cat', '/tmp/' + name, binary=True)
        require(bool(payload), 'empty backup')
        return hashlib.sha256(payload).hexdigest()
    def restore(name):
        docker('exec', pg, 'dropdb', '-U', 'fixture', '--force', 'fixture')
        docker('exec', pg, 'createdb', '-U', 'fixture', 'fixture')
        docker('exec', pg, 'pg_restore', '-U', 'fixture', '-d', 'fixture', '--exit-on-error', '/tmp/' + name)
    def semantic_fixture(dims, base=None, seed=False, endpoint=None, via_server=False):
        # SQL seeds synthetic legacy rows; the Server API must perform the read.
        require(dims in (768, 1024), 'unexpected fixture dimension')
        name = f'semantic-upgrade-{dims}'
        model = f'fixture-{dims}'
        table = 'semantic_chunk_vectors' if dims == 1024 else 'semantic_chunk_vectors_any'
        vector = f"('[' || array_to_string(array_prepend(1::real, array_fill(0::real, ARRAY[{dims - 1}])), ',') || ']')::vector"
        if seed:
            endpoint = endpoint or f'http://{prefix}-embedding:8787/v1'
            yaml = (f'apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\n'
                    f'spec:\n  provider: openai-compatible\n  endpoint: {endpoint}\n'
                    f'  models: {{embed: [{model}]}}\n  inference: {{embedDimensions: {dims}, allowTestBackend: true}}\n'
                    '  budgets: {dailyTotalTokens: 1000000}\n')
            req = urllib.request.Request(base + '/v1/providers', data=yaml.encode(), method='POST',
                headers={'Authorization': 'Bearer fixture-writer', 'X-Munarium-Uid': 'fixture', 'Content-Type': 'text/yaml'})
            with urllib.request.urlopen(req, timeout=30) as response:
                require(response.status == 200, 'fixture provider rejected')
            probe = request(base, f'/v1/providers/{name}/inference-probe', {}, management=True)
            require(probe.get('passed') is True, 'fixture inference probe failed')
            require(re.fullmatch(r'[0-9a-f]{16}', str(probe.get('endpoint_fingerprint', ''))) is not None,
                    'fixture endpoint fingerprint invalid')
            descriptor = {'provider_config': name, 'endpoint': probe['endpoint_fingerprint'],
                          'model': model, 'dims': dims, 'query_instruction': '', 'passage_instruction': '',
                          'normalize': 'l2', 'truncation': 'refuse'}
            canonical = json.dumps(descriptor, sort_keys=True, separators=(',', ':'))
            identity = 'sem-' + hashlib.sha256(canonical.encode()).hexdigest()[:16]
            manifest = json.dumps({'semantic': {'identity': identity, 'dims': dims, 'descriptor': descriptor}}, separators=(',', ':'))
            source = name + '-source'
            content = b'semantic upgrade fixture'
            source_hash = hashlib.sha256(content).hexdigest()
            embedding = json.dumps({'model': model, 'policy': 'require'}, separators=(',', ':'))
            extra_column = '' if dims == 1024 else ',dims'
            extra_value = '' if dims == 1024 else f',{dims}'
            statements = (
                f"CREATE TABLE collection_chunks_p_semantic_upgrade_{dims} PARTITION OF collection_chunks FOR VALUES IN ('{name}'); "
                "INSERT INTO collections (tenant_id,id,name,shape_ref) VALUES "
                f"('fixture','{name}','{name}','fixture'); "
                "INSERT INTO sources (tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len) VALUES "
                f"('fixture','{source}','{name}.txt','{source_hash}','text/plain','pg://source_blobs/fixture/{name}.txt','pg',{len(content)}); "
                f"INSERT INTO source_blobs (tenant_id,blob_name,bytes) VALUES ('fixture','fixture/{name}.txt',decode('{content.hex()}','hex')); "
                f"INSERT INTO collection_sources (tenant_id,collection_id,source_id) VALUES ('fixture','{name}','{source}'); "
                "INSERT INTO index_versions (tenant_id,id,shape_ref,collection_id,manifest,active) VALUES "
                f"('fixture','{name}','fixture','{name}','{manifest}'::jsonb,true); "
                "INSERT INTO collection_chunks (tenant_id,collection_id,index_version_id,chunk_id,source_id,source_hash,ordinal,text) VALUES "
                f"('fixture','{name}','{name}','fixture-chunk','{source}','{source_hash}',0,'semantic upgrade fixture'); "
                f"INSERT INTO {table} (tenant_id,collection_id,index_version_id,chunk_id,embedding{extra_column}) VALUES "
                f"('fixture','{name}','{name}','fixture-chunk'," + vector + extra_value + "); "
                "INSERT INTO collection_inference_bindings (tenant_id,collection_id,revision,state,provider_config,embedding,shadow,timeout_ms,semantic_index_id,updated_by) VALUES "
                f"('fixture','{name}',1,'enrolled','{name}','{embedding}'::jsonb,'{{}}'::jsonb,5000,'{name}','fixture');"
            )
            docker('exec', pg, 'psql', '-U', 'fixture', '-d', 'fixture', '-v', 'ON_ERROR_STOP=1', '-c', statements)
            if via_server:
                require(dims == 1024, 'legacy builder fixture dimension mismatch')
                setup = (f"DELETE FROM semantic_chunk_vectors WHERE tenant_id='fixture' AND index_version_id='{name}'; "
                         f"DELETE FROM collection_chunks WHERE tenant_id='fixture' AND index_version_id='{name}'; "
                         f"DELETE FROM index_versions WHERE tenant_id='fixture' AND id='{name}'; "
                         f"INSERT INTO index_versions (tenant_id,id,shape_ref,collection_id,manifest,active) VALUES ('fixture','{name}-hash','fixture','{name}','{{}}'::jsonb,true); "
                         f"UPDATE collection_inference_bindings SET state='bound',semantic_index_id=NULL WHERE tenant_id='fixture' AND collection_id='{name}';")
                docker('exec', pg, 'psql', '-U', 'fixture', '-d', 'fixture', '-v', 'ON_ERROR_STOP=1', '-c', setup)
                job = request(base, '/v1/index-build-jobs', {'kind': 'semantic', 'collection_id': name})
                for _ in range(120):
                    job = request(base, '/v1/index-build-jobs/' + job['job_id'])
                    if job.get('state') == 'succeeded':
                        break
                    require(job.get('state') not in ('failed', 'cancelled'), 'legacy semantic build failed')
                    time.sleep(1)
                else:
                    raise ValueError('legacy semantic build timed out')
                binding = request(base, f'/v1/collections/{name}/inference', management=True)
                require(binding.get('semantic_index_id'), 'legacy semantic build index missing')
                request(base, f'/v1/collections/{name}/inference/enroll',
                        {'expected_revision': binding['revision']}, management=True)
        sql = (f"SELECT c.text FROM {table} v JOIN collection_chunks c "
               "ON c.tenant_id=v.tenant_id AND c.collection_id=v.collection_id "
               "AND c.index_version_id=v.index_version_id AND c.chunk_id=v.chunk_id "
               "JOIN index_versions i ON i.tenant_id=v.tenant_id AND i.id=v.index_version_id "
               f"WHERE v.tenant_id='fixture' AND v.collection_id='{name}' "
               f"AND v.index_version_id=(SELECT semantic_index_id FROM collection_inference_bindings WHERE tenant_id='fixture' AND collection_id='{name}') AND i.manifest->'semantic'->>'dims'='{dims}' "
               "ORDER BY v.embedding <=> " + vector + " LIMIT 1")
        require(docker('exec', pg, 'psql', '-U', 'fixture', '-d', 'fixture', '-tAc', sql) == 'semantic upgrade fixture', 'semantic SQL assertion failed')
        if base:
            verify_semantic_search(base, name, dims)
    def marker(base, version_id):
        facts = request(base, f'/v1/versions/{version_id}/facts')['facts']
        require(any(x.get('subject') == 'fixture' and x.get('key') == 'marker' and x.get('value') == 'before-upgrade' for x in facts), 'baseline data missing')
    try:
        with extracted_layout(archive, index) as layout, tempfile.TemporaryDirectory(prefix=prefix + '-docker-') as docker_dir:
            docker_archive = Path(docker_dir) / 'image.tar'
            subprocess.run(['skopeo', '--override-os', 'linux', '--override-arch', 'amd64', 'copy', 'oci:' + str(layout) + ':candidate', 'docker-archive:' + str(docker_archive) + ':' + candidate], check=True)
            # Loading may create the tag before failing; attempt its removal even then.
            image_loaded = True
            subprocess.run(['docker', 'load', '--input', str(docker_archive)], check=True)
        with tarfile.open(archive, 'r:*') as tar:
            manifest = json.load(tar.extractfile('blobs/sha256/' + manifests['amd64'][7:]))
        require(docker('image', 'inspect', '--format', '{{.Id}}', candidate) == manifest['config']['digest'], 'loaded image identity mismatch')
        docker('network', 'create', prefix)
        network = True
        docker('run', '-d', '--rm', '--name', pg, '--network', prefix, '-e', 'POSTGRES_USER=fixture', '-e', 'POSTGRES_PASSWORD=fixture-local', '-e', 'POSTGRES_DB=fixture', PG)
        containers.append(pg)
        for _ in range(60):
            if subprocess.run(['docker', 'exec', pg, 'pg_isready', '-U', 'fixture'], capture_output=True).returncode == 0:
                break
            time.sleep(1)
        else:
            raise ValueError('database not ready')
        stub = prefix + '-embedding'
        docker('run', '-d', '--rm', '--name', stub, '--network', prefix,
               '-v', str(Path(__file__).with_name('semantic_stub.py').resolve()) + ':/fixture.py:ro',
               PYTHON, 'python', '/fixture.py')
        containers.append(stub)
        docker('pull', BASELINE)
        old = prefix + '-old'
        base = launch(old, BASELINE, '1.5.1')
        version_id = request(base, '/v1/versions', {})['version_id']
        request(base, f'/v1/versions/{version_id}/claims', {'claim_type': 'fact', 'subject': 'fixture', 'key': 'marker', 'value': 'before-upgrade'})
        semantic_fixture(1024, base, seed=True, via_server=True)
        stop_container(old)
        pre_hash = backup('pre.dump')
        checks['pre-upgrade-backup'] = True
        current = prefix + '-new'
        base = launch(current, candidate, version)
        marker(base, version_id)
        semantic_fixture(1024, base)
        checks['legacy-1024-fixture-searchable-after-upgrade'] = True
        semantic_fixture(768, base, seed=True)
        checks['semantic-768-fixture-searchable-after-upgrade'] = True
        checks['upgrade-preservation'] = True
        stop_container(current)
        restore('pre.dump')
        previous = prefix + '-restored-old'
        base = launch(previous, BASELINE, '1.5.1')
        marker(base, version_id)
        semantic_fixture(1024, base)
        checks['previous-release-restore'] = True
        stop_container(previous)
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
        stop_container(active)
        reopened = prefix + '-reopened'
        base = launch(reopened, candidate, version)
        verify_active(lambda path, body=None, **kw: request(base, path, body, **kw), profile, replay, source_id)
        marker(base, version_id)
        checks['process-reopen'] = True
        semantic_fixture(768, base, seed=True)
        stop_container(reopened)
        active_hash = backup('active.dump')
        restore('active.dump')
        restored = prefix + '-restored-new'
        base = launch(restored, candidate, version)
        verify_active(lambda path, body=None, **kw: request(base, path, body, **kw), profile, replay, source_id)
        marker(base, version_id)
        semantic_fixture(1024, base)
        checks['legacy-1024-fixture-searchable-after-restore'] = True
        semantic_fixture(768, base)
        checks['semantic-768-fixture-searchable-after-restore'] = True
        checks['compatible-restore'] = True
        require(set(checks) == UPGRADE_CHECKS and all(checks.values()), 'upgrade coverage incomplete')
        receipt = {'revision': revision, 'index_digest': index, 'baseline': BASELINE, 'backup_sha256': pre_hash, 'activated_backup_sha256': active_hash, 'checks': checks}
    finally:
        cleanup_resources(containers, prefix, network, candidate, image_loaded)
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
