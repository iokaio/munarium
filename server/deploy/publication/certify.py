# SPDX-License-Identifier: Apache-2.0
"""Native, disposable container and pinned Ollama qualification on Linux."""
import argparse
import json
import platform
import tarfile
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

from evidence import PLATFORM_CHECKS, audit_archive, require
import scanner
from oci_layout import extracted_layout

ROOT = Path(__file__).resolve().parents[3]


def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, **kwargs)


def native_arch(machine):
    result = {'x86_64': 'amd64', 'aarch64': 'arm64', 'arm64': 'arm64'}.get(machine)
    require(result is not None, 'unsupported runner architecture')
    return result


def wait_http(url):
    for _ in range(120):
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return response.read()
        except OSError:
            time.sleep(1)
    raise ValueError('server did not become ready')


def check_unauthenticated():
    try:
        request = urllib.request.Request('http://127.0.0.1:28080/v1/providers', headers={'X-Munarium-Uid': 'certification-fixture'})
        urllib.request.urlopen(request, timeout=10)
    except urllib.error.HTTPError as error:
        require(error.code == 401, f'unexpected REST authentication response: {error.code}')
    else:
        raise ValueError('REST authentication was bypassed')
    import grpc
    with grpc.insecure_channel('127.0.0.1:25051') as channel:
        try:
            channel.unary_unary('/mmp.v1.ProviderService/ProviderHealth')(b'', metadata=(('munarium-uid', 'certification-fixture'),), timeout=10)
        except grpc.RpcError as error:
            require(error.code() == grpc.StatusCode.UNAUTHENTICATED, 'unexpected gRPC authentication response')
        else:
            raise ValueError('gRPC authentication was bypassed')


def certify(archive, arch, version, revision, output, source_root=ROOT, pulled=False):
    require(not output.exists(), 'certification receipt already exists')
    require(native_arch(platform.machine()) == arch, 'runner architecture mismatch')
    index, manifests = audit_archive(archive, version, revision)
    project = 'munarium-cert-' + uuid.uuid4().hex[:16]
    image = project + ':candidate'
    checks = {}
    image_loaded = False
    with tempfile.TemporaryDirectory(prefix=project) as directory:
        tmp = Path(directory)
        tool = tmp / 'trivy'
        scanner.install(arch, tool)
        empty_ignore = tmp / 'empty.trivyignore'
        empty_ignore.write_text('', encoding='utf-8')
        overlay = tmp / 'compose.json'
        # The loopback auth and persistence probes and the disposable Ollama
        # service use plaintext within this certification fixture.
        overlay.write_text(json.dumps({'services': {'server': {
            'image': image, 'build': None,
            'environment': {'MUNARIUM_TLS': 'disabled', 'MUNARIUM_OUTBOUND_TLS': 'optional'},
        }}}), encoding='utf-8')
        compose = ['docker', 'compose', '-p', project, '-f', str(source_root / 'server/deploy/ollama/compose.yaml'), '-f', str(overlay)]
        try:
            if pulled:
                reference = 'docker.io/iokaio/munarium@' + index
                run('docker', 'pull', '--platform', 'linux/' + arch, reference)
                run('docker', 'tag', reference, image)
            else:
                with extracted_layout(archive, index) as layout, tempfile.TemporaryDirectory(prefix=project + '-docker-') as docker_dir:
                    docker_archive = Path(docker_dir) / 'image.tar'
                    run('skopeo', '--override-os', 'linux', '--override-arch', arch, 'copy', 'oci:' + str(layout) + ':candidate', 'docker-archive:' + str(docker_archive) + ':' + image)
                    run('docker', 'load', '--input', str(docker_archive))
            image_loaded = True
            with tarfile.open(archive, 'r:*') as tar:
                manifest = json.load(tar.extractfile('blobs/sha256/' + manifests[arch][7:]))
            image_id = run('docker', 'image', 'inspect', '--format', '{{.Id}}', image, capture_output=True).stdout.strip()
            require(image_id == manifest['config']['digest'], 'loaded image config differs from audited manifest')
            checks['oci-audit'] = True
            run(str(tool), 'image', '--image-src', 'docker', '--scanners', 'vuln', '--severity', 'HIGH,CRITICAL', '--exit-code', '1', '--ignorefile', str(empty_ignore), '--format', 'json', '--output', str(output.with_name(output.stem + '-vulnerabilities.json')), image)
            checks['vulnerabilities'] = True
            run(str(tool), 'image', '--image-src', 'docker', '--scanners', 'secret', '--exit-code', '1', '--ignorefile', str(empty_ignore), '--format', 'json', '--output', str(output.with_name(output.stem + '-secrets.json')), image)
            checks['secrets'] = True
            run(*compose, 'up', '-d', '--wait', 'ollama', 'postgres')
            for model in ('qwen3:1.7b', 'all-minilm:22m'):
                run(*compose, 'exec', '-T', 'ollama', 'ollama', 'pull', model)
            run('pwsh', '-NoProfile', '-File', str(source_root / 'server/deploy/ollama/Test-Ollama.ps1'), '-OutputPath', str(output.with_name(output.stem + '-ollama-environment.json')))
            run(*compose, '--profile', 'server', 'up', '-d', '--no-build', 'server')
            wait_http('http://127.0.0.1:28080/readyz')
            checks['readiness'] = True
            body = json.loads(wait_http('http://127.0.0.1:28080/version'))
            require(body.get('version') == version, 'running image version mismatch')
            checks['version'] = True
            check_unauthenticated()
            checks['rest-auth'] = checks['grpc-auth'] = True
            container = run(*compose, 'ps', '-q', 'server', capture_output=True).stdout.strip()
            require(bool(container), 'server container missing')
            cli = subprocess.run(['docker', 'exec', container, '/mmctl'], capture_output=True, text=True)
            require(cli.returncode == 2 and 'usage' in (cli.stdout + cli.stderr).lower(), 'CLI check failed')
            checks['cli'] = True
            suite = source_root / 'server/deploy/ollama/test_integration.py'
            first = output.with_name(output.stem + '-ollama-first.json')
            run(sys.executable, str(suite), '--expected-version', version, '--output', str(first))
            run(*compose, '--profile', 'server', 'up', '-d', '--no-build', '--no-deps', '--force-recreate', 'server')
            wait_http('http://127.0.0.1:28080/readyz')
            run(sys.executable, str(suite), '--expected-version', version, '--verify-persisted', str(first), '--output', str(output.with_name(output.stem + '-ollama-reopen.json')))
            checks['ollama'] = checks['persistence'] = True
            require(set(checks) == PLATFORM_CHECKS and all(checks.values()), 'incomplete certification')
            receipt = {'revision': revision, 'index_digest': index, 'manifest_digest': manifests[arch], 'architecture': arch, 'stage': 'pulled' if pulled else 'local', 'checks': checks}
        finally:
            try:
                run(*compose, '--profile', 'server', 'down', '--volumes', '--remove-orphans')
            finally:
                removed = subprocess.run(['docker', 'image', 'rm', image], check=False, capture_output=True)
                if image_loaded:
                    require(removed.returncode == 0, 'failed to remove the certification image')
        output.write_text(json.dumps(receipt, indent=2) + '\n', encoding='utf-8')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--archive', type=Path, required=True)
    parser.add_argument('--arch', choices=('amd64', 'arm64'), required=True)
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--source-root', type=Path, default=ROOT)
    parser.add_argument('--pulled', action='store_true')
    args = parser.parse_args()
    try:
        certify(args.archive, args.arch, args.version, args.revision, args.output, args.source_root, args.pulled)
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(f'certification failed: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
