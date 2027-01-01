# SPDX-License-Identifier: Apache-2.0
"""Publish or promote only an independently verified Server image digest."""
import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

from evidence import DIGEST, PLATFORMS, PLATFORM_CHECKS, REVISION, VERSION, require, tag_on_main, validate
from source import get_checks

IMAGE = 'docker.io/iokaio/munarium'
IDENTITY = 'https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main'
ISSUER = 'https://token.actions.githubusercontent.com'
NUMERIC = re.compile(r'^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:\.(0|[1-9][0-9]*))?$')


class Registry:
    image = IMAGE

    def __init__(self, binary):
        self.binary = str(binary)

    def run(self, *args):
        return subprocess.run([self.binary, *args], check=True, capture_output=True, text=True).stdout.strip()

    def tags(self):
        return set(self.run('tag', 'ls', self.image, '--format', '{{range .Tags}}{{println .}}{{end}}').splitlines())

    def digest(self, reference):
        result = self.run('image', 'digest', reference, '--require-list')
        require(DIGEST.fullmatch(result) is not None, 'registry returned invalid digest')
        return result

    def copy(self, source, tag):
        self.run('image', 'copy', source, self.image + ':' + tag)


def check_targets(registry, version, revision, candidate_number, digest=None, publish_run=False):
    require(VERSION.fullmatch(version) is not None and REVISION.fullmatch(revision) is not None and re.fullmatch(r'[1-9][0-9]*', candidate_number) is not None, 'invalid publication identity')
    tags = registry.tags()
    target = (version, version + '-rc.' + candidate_number, 'sha-' + revision)
    stable = [tuple(map(int, tag.split('.'))) for tag in tags if NUMERIC.fullmatch(tag) and len(tag.split('.')) == 3]
    current = tuple(map(int, version.split('.')))
    require(all(item <= current for item in stable), 'release would move latest backward')
    for tag in target:
        if tag in tags:
            require(publish_run, f'{tag}: tag already exists')
            if digest is not None:
                require(registry.digest(registry.image + ':' + tag) == digest, f'{tag}: existing digest mismatch')
    return tags


def publish(registry, archive, version, revision, candidate_number, digest):
    require(DIGEST.fullmatch(digest) is not None, 'invalid digest')
    tags = check_targets(registry, version, revision, candidate_number, digest, True)
    rc = version + '-rc.' + candidate_number
    if rc not in tags:
        registry.run('image', 'import', registry.image + ':' + rc, str(archive))
    require(registry.digest(registry.image + ':' + rc) == digest, 'registry changed imported index')


def tag_signed(registry, version, revision, candidate_number, digest):
    tags = check_targets(registry, version, revision, candidate_number, digest, True)
    rc = version + '-rc.' + candidate_number
    require(rc in tags and registry.digest(registry.image + ':' + rc) == digest, 'candidate missing or changed')
    sha = 'sha-' + revision
    if sha not in tags:
        registry.copy(registry.image + '@' + digest, sha)
    require(registry.digest(registry.image + ':' + sha) == digest, 'source tag digest mismatch')


def promote(registry, version, revision, candidate_number, digest):
    require(DIGEST.fullmatch(digest) is not None, 'invalid digest')
    tags = check_targets(registry, version, revision, candidate_number, digest, True)
    for tag in (version + '-rc.' + candidate_number, 'sha-' + revision):
        require(tag in tags and registry.digest(registry.image + ':' + tag) == digest, f'{tag}: candidate identity mismatch')
    alias = '.'.join(version.split('.')[:2])
    before = {tag: registry.digest(registry.image + ':' + tag) for tag in tags if NUMERIC.fullmatch(tag) and tag not in (alias, version)}
    for tag in (version, alias, 'latest'):
        if tag != version or tag not in tags:
            registry.copy(registry.image + '@' + digest, tag)
        require(registry.digest(registry.image + ':' + tag) == digest, f'{tag}: digest mismatch')
    after = registry.tags()
    require(set(before).issubset(after), 'previous numeric tag disappeared')
    require(all(registry.digest(registry.image + ':' + tag) == expected for tag, expected in before.items()), 'previous numeric tag changed')
    return before


def check_pulled(records, evidence, required=PLATFORM_CHECKS, platforms=PLATFORMS):
    require(set(records) == set(platforms), 'pulled platform evidence incomplete')
    for arch, item in records.items():
        require(item.get('revision') == evidence['revision'] and item.get('index_digest') == evidence['index_digest'] and item.get('manifest_digest') == evidence['platforms'][arch]['manifest_digest'] and item.get('architecture') == arch and item.get('stage') == 'pulled', f'{arch}: pulled identity mismatch')
        checks = item.get('checks')
        require(isinstance(checks, dict) and set(checks) == required and all(value is True for value in checks.values()), f'{arch}: pulled checks incomplete')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('mode', choices=('plan', 'candidate', 'tag-signed', 'promote'))
    parser.add_argument('--archive', type=Path)
    parser.add_argument('--evidence', type=Path)
    parser.add_argument('--publish-run', action='store_true')
    parser.add_argument('--digest')
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--candidate', required=True)
    parser.add_argument('--regctl', type=Path, required=True)
    parser.add_argument('--pulled-amd64', type=Path)
    parser.add_argument('--pulled-arm64', type=Path)
    parser.add_argument('--result', type=Path)
    args = parser.parse_args()
    try:
        registry = Registry(args.regctl)
        if args.mode == 'plan':
            require(args.digest is None or DIGEST.fullmatch(args.digest) is not None, 'invalid digest')
            check_targets(registry, args.version, args.revision, args.candidate, digest=args.digest, publish_run=args.publish_run)
            return 0
        require(args.evidence is not None and args.archive is not None, 'archive and evidence required')
        data = json.loads(args.evidence.read_text(encoding='utf-8'))
        validate(data, args.archive, args.version, args.revision)
        tag_on_main('v' + args.version, args.revision)
        get_checks(args.revision)
        if args.mode == 'candidate':
            publish(registry, args.archive, args.version, args.revision, args.candidate, data['index_digest'])
        elif args.mode == 'tag-signed':
            subprocess.run(['cosign', 'verify', '--certificate-identity', IDENTITY, '--certificate-oidc-issuer', ISSUER, IMAGE + '@' + data['index_digest']], check=True, stdout=subprocess.DEVNULL)
            tag_signed(registry, args.version, args.revision, args.candidate, data['index_digest'])
        else:
            require(args.pulled_amd64 is not None and args.pulled_arm64 is not None and args.result is not None, 'pulled receipts or result path missing')
            check_pulled({'amd64': json.loads(args.pulled_amd64.read_text(encoding='utf-8')), 'arm64': json.loads(args.pulled_arm64.read_text(encoding='utf-8'))}, data)
            subprocess.run(['cosign', 'verify', '--certificate-identity', IDENTITY, '--certificate-oidc-issuer', ISSUER, IMAGE + '@' + data['index_digest']], check=True, stdout=subprocess.DEVNULL)
            previous = promote(registry, args.version, args.revision, args.candidate, data['index_digest'])
            args.result.write_text(json.dumps({'version': args.version, 'revision': args.revision, 'index_digest': data['index_digest'], 'previous_numeric_tags': previous}, indent=2) + '\n', encoding='utf-8')
    except (ValueError, OSError, KeyError, subprocess.CalledProcessError) as error:
        print(f'registry operation refused: {error}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
