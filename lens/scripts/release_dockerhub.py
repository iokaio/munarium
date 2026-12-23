# SPDX-License-Identifier: Apache-2.0
"""Stage, sign, attest and promote certified OCI images on Docker Hub."""
import argparse
import json
import re
import subprocess
import urllib.error
import urllib.parse
import urllib.request

DIGEST = re.compile(r"sha256:[0-9a-f]{64}\Z")
REVISION = re.compile(r"[0-9a-f]{40}\Z")
VERSION = re.compile(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
IDENTITY = 'https://github.com/iokaio/munarium-lens/.github/workflows/release.yml@refs/heads/main'
ISSUER = 'https://token.actions.githubusercontent.com'

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None

DESTINATION = 'docker.io/iokaio/munarium-lens'
HUB = 'https://hub.docker.com/v2/namespaces/iokaio/repositories/munarium-lens/tags'
REGISTRY = 'https://registry-1.docker.io/v2/iokaio/munarium-lens/manifests/'
AUTH = 'https://auth.docker.io/token?service=registry.docker.io&scope=repository%3Aiokaio%2Fmunarium-lens%3Apull'
ACCEPT = ', '.join(('application/vnd.oci.image.index.v1+json',
                    'application/vnd.oci.image.manifest.v1+json',
                    'application/vnd.docker.distribution.manifest.list.v2+json',
                    'application/vnd.docker.distribution.manifest.v2+json'))
TAG = re.compile(r'[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}\Z')


class Hub:
    """List a public repository and resolve tag digests at the registry."""
    def __init__(self, open_url=None):
        self.open = open_url or urllib.request.build_opener(NoRedirect()).open
        self.token = None

    def tags(self):
        names = set()
        for page in range(1, 101):
            with self.open(urllib.request.Request(f'{HUB}?page_size=100&page={page}',
                                                  headers={'User-Agent': 'lens-release'}), timeout=30) as response:
                payload = json.load(response)
            if not isinstance(payload, dict) or 'next' not in payload or not isinstance(payload.get('results'), list):
                raise ValueError('invalid Docker Hub tag listing')
            for entry in payload['results']:
                tag = entry.get('name') if isinstance(entry, dict) else None
                if not isinstance(tag, str) or not TAG.fullmatch(tag):
                    raise ValueError('invalid Docker Hub tag')
                names.add(tag)
            if payload.get('next') is None:
                return names
            if not isinstance(payload['next'], str):
                raise ValueError('invalid Docker Hub pagination')
        raise ValueError('Docker Hub tag listing is too long')

    def _token(self):
        if self.token is None:
            with self.open(urllib.request.Request(AUTH, headers={'User-Agent': 'lens-release'}), timeout=30) as response:
                token = json.load(response).get('token')
            if not isinstance(token, str) or not token:
                raise ValueError('Docker Hub pull token unavailable')
            self.token = token
        return self.token

    def digest(self, tag):
        if not TAG.fullmatch(tag):
            raise ValueError('invalid Docker Hub tag')
        digest = ''
        for attempt in range(2):
            request = urllib.request.Request(REGISTRY + urllib.parse.quote(tag, safe=''), method='HEAD',
                headers={'Authorization': 'Bearer ' + self._token(), 'Accept': ACCEPT, 'User-Agent': 'lens-release'})
            try:
                with self.open(request, timeout=30) as response:
                    digest = response.headers.get('Docker-Content-Digest', '')
                break
            except urllib.error.HTTPError as error:
                if error.code == 404:
                    return None
                if error.code == 401 and attempt == 0:
                    self.token = None
                    continue
                raise
        if not DIGEST.fullmatch(digest):
            raise ValueError('invalid Docker Hub manifest digest')
        return digest


def check(registry, version, revision, digest, variant):
    if not VERSION.fullmatch(version) or version == '0.0.0' or not REVISION.fullmatch(revision) or not DIGEST.fullmatch(digest):
        raise ValueError('invalid release identity')
    if variant not in ('cpu', 'cuda'):
        raise ValueError('invalid image variant')
    suffix = '-cuda' if variant == 'cuda' else ''
    tags = registry.tags()
    current = tuple(map(int, version.split('.')))
    stable = []
    for tag in tags:
        number = tag.removesuffix(suffix) if suffix and tag.endswith(suffix) else tag if not suffix else ''
        if VERSION.fullmatch(number):
            stable.append((tag, tuple(map(int, number.split('.')))))
    if any(number > current for _, number in stable):
        raise ValueError('release could move latest backward')
    latest = registry.digest('latest' + suffix)
    if latest is not None and not any(registry.digest(tag) == latest for tag, _ in stable):
        raise ValueError('latest does not match a known release version')
    for tag in (version + suffix, 'sha-' + revision + suffix):
        existing = registry.digest(tag)
        if existing is not None and existing != digest:
            raise ValueError('existing immutable tag has another digest')
    return tags


def run(command, **kwargs):
    return subprocess.run(command, check=True, **kwargs)


def resolve(image, execute=run):
    result = execute(['crane', 'digest', image], capture_output=True, text=True)
    digest = result.stdout.strip()
    if not DIGEST.fullmatch(digest):
        raise ValueError('registry returned an invalid digest')
    return digest


def verify(image, identity, execute=run):
    execute(['cosign', 'verify', '--certificate-identity', identity,
             '--certificate-oidc-issuer', ISSUER, image], stdout=subprocess.DEVNULL)


def stage(registry, version, revision, digest, variant, layout, execute=run):
    check(registry, version, revision, digest, variant)
    target = DESTINATION + '@' + digest
    # Push the certified layout by digest; no release tags move until all
    # signatures and predicates have been created and verified.
    execute(['skopeo', 'copy', '--all', '--preserve-digests',
             'oci:' + layout + ':release', 'docker://' + target])
    if resolve(target, execute) != digest:
        raise ValueError('staged image digest differs from certified digest')
    execute(['cosign', 'sign', '--yes', target])
    execute(['cosign', 'attest', '--yes', '--type', 'cyclonedx',
             '--predicate', 'dist/sbom.cdx.json', target])
    execute(['cosign', 'attest', '--yes', '--type',
             'https://ioka.io/munarium-lens/release-evidence/v1',
             '--predicate', 'dist/release-evidence.json', target])
    verify(target, IDENTITY, execute)
    for predicate in ('cyclonedx', 'https://ioka.io/munarium-lens/release-evidence/v1'):
        execute(['cosign', 'verify-attestation', '--check-claims=true', '--type', predicate,
                 '--certificate-identity', IDENTITY,
                 '--certificate-oidc-issuer', ISSUER, target], stdout=subprocess.DEVNULL)


def promote(registry, version, revision, digest, variant, execute=run):
    check(registry, version, revision, digest, variant)
    target = DESTINATION + '@' + digest
    suffix = '-cuda' if variant == 'cuda' else ''
    for tag in ('sha-' + revision + suffix, version + suffix,
                '.'.join(version.split('.')[:2]) + suffix, 'latest' + suffix):
        existing = registry.digest(tag)
        if tag in ('sha-' + revision + suffix, version + suffix) and existing is not None:
            if existing != digest:
                raise ValueError('immutable tag differs from certified digest')
        else:
            execute(['crane', 'copy', target, DESTINATION + ':' + tag])
        if resolve(DESTINATION + ':' + tag, execute) != digest:
            raise ValueError('promoted tag differs from certified digest')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('phase', choices=('stage', 'promote'))
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--digest', required=True)
    parser.add_argument('--layout')
    parser.add_argument('--variant', choices=('cpu', 'cuda'), default='cpu')
    args = parser.parse_args()
    if args.phase == 'stage':
        if not args.layout:
            parser.error('stage requires --layout')
        stage(Hub(), args.version, args.revision, args.digest, args.variant, args.layout)
    else:
        promote(Hub(), args.version, args.revision, args.digest, args.variant)
    print('Docker Hub image signed, attested and promoted')


if __name__ == '__main__':
    main()
