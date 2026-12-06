# SPDX-License-Identifier: Apache-2.0
"""Check the annotated release tag, source version, and exact-commit main CI."""
import argparse
import json
import os
import subprocess
import sys
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

from evidence import FIRST_TARGET, REQUIRED_CI, REVISION, VERSION, require, tag_on_main

REQUIRED = REQUIRED_CI


def validate_checks(runs, revision):
    require(REVISION.fullmatch(revision) is not None, 'invalid revision')
    latest = {}
    for run in runs:
        name = run.get('name')
        if (name in REQUIRED and run.get('head_sha') == revision
                and run.get('app', {}).get('slug') == 'github-actions'
                and run.get('check_suite', {}).get('head_branch') == 'main'):
            if name not in latest or run['id'] > latest[name]['id']:
                latest[name] = run
    require(set(latest) == REQUIRED, 'required main CI checks missing')
    require(all(run.get('status') == 'completed' and run.get('conclusion') == 'success' for run in latest.values()), 'main CI is not green')
    return [{'name': name, 'id': latest[name]['id'], 'url': latest[name]['html_url'], 'conclusion': 'success'} for name in sorted(latest)]


def get_checks(revision):
    require(REVISION.fullmatch(revision) is not None, 'invalid revision')
    headers = {'Accept': 'application/vnd.github+json', 'User-Agent': 'munarium-release-verifier', 'X-GitHub-Api-Version': '2022-11-28'}
    token = os.environ.get('GITHUB_TOKEN')
    if token:
        headers['Authorization'] = 'Bearer ' + token
    def api(path):
        request = urllib.request.Request('https://api.github.com/repos/iokaio/munarium/' + path, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.load(response)
        except urllib.error.HTTPError as error:
            authentication = 'authenticated' if token else 'anonymous'
            raise ValueError(f'GitHub API HTTP {error.code} ({authentication})') from None
        except OSError:
            authentication = 'authenticated' if token else 'anonymous'
            raise ValueError(f'GitHub API request failed ({authentication})') from None
    runs = []
    for page in range(1, 21):
        batch = api(f'commits/{revision}/check-runs?per_page=100&page={page}')['check_runs']
        runs.extend(batch)
        if len(batch) < 100:
            break
    else:
        raise ValueError('too many check pages')
    suites = {}
    for run in runs:
        if run.get('name') not in REQUIRED or run.get('app', {}).get('slug') != 'github-actions':
            continue
        suite_id = run.get('check_suite', {}).get('id')
        require(isinstance(suite_id, int) and suite_id > 0, 'invalid suite identity')
        if suite_id not in suites:
            suites[suite_id] = api(f'check-suites/{suite_id}')
        suite = suites[suite_id]
        require(suite.get('head_sha') == revision, 'suite source mismatch')
        run['check_suite'] = suite
    return validate_checks(runs, revision)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--version', required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    try:
        require(VERSION.fullmatch(args.version) is not None and args.version == FIRST_TARGET, 'version is not the reviewed first target')
        tag_on_main('v' + args.version, args.revision)
        manifest = subprocess.run(['git', 'show', args.revision + ':server/Cargo.toml'], check=True, capture_output=True, text=True).stdout
        version = tomllib.loads(manifest)['workspace']['package']['version']
        require(version == args.version, 'workspace version mismatch')
        checks = get_checks(args.revision)
        args.output.write_text(json.dumps({'version': args.version, 'revision': args.revision, 'checks': checks}, indent=2) + '\n', encoding='utf-8')
    except (ValueError, OSError, KeyError, subprocess.CalledProcessError) as error:
        print(f'source verification failed: {error}', file=sys.stderr)
        return 1
    print('source tag, version and main CI verified')
    return 0


if __name__ == '__main__':
    sys.exit(main())
