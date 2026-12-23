# SPDX-License-Identifier: Apache-2.0
"""Check source identity and the required push CI runs for a Matrix release."""
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

# Names are the Matrix push checks, rather than the PR-only DCO check. Match
# the workflow run too, so another workflow cannot supply a similarly named job.
REQUIRED = {
    'matrix-ci.yml': {
        'fmt · clippy · deny · boundaries', 'contract schemas and examples',
        'unit · store · conformance', 'image builds distroless',
        "python · dotnet · java clients — offline, then live against this branch's Matrix",
    },
    'repo-hygiene.yml': {'private material, licences and notices'},
    'matrix-server-contract.yml': {
        'against a REAL munarium-server (compose tier)',
        'against released munarium-server v1.4.0',
    },
}


def validate(version, revision, ref, workspace_version, workflow_runs, jobs_by_run):
    errors = []
    if not re.fullmatch(r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)', version):
        errors.append('version must be a canonical major.minor.patch')
    if not re.fullmatch(r'[0-9a-f]{40}', revision):
        errors.append('revision must be a full commit SHA')
    if ref != 'refs/heads/main':
        errors.append('dispatch must be from main')
    if version != workspace_version:
        errors.append('version differs from Cargo workspace')
    for workflow, required in REQUIRED.items():
        runs = [r for r in workflow_runs if r.get('path', '').split('@', 1)[0] == '.github/workflows/' + workflow
                and r.get('head_sha') == revision and r.get('event') == 'push'
                and r.get('head_branch') == 'main']
        if not runs:
            errors.append(f'{workflow}: no main push run for the commit')
            continue
        latest = max(runs, key=lambda r: r['id'])
        if latest.get('status') != 'completed' or latest.get('conclusion') != 'success':
            errors.append(f'{workflow}: latest main push run did not succeed')
            continue
        jobs = jobs_by_run.get(latest['id'], [])
        for name in required:
            matching = [job for job in jobs if job.get('name') == name]
            if len(matching) != 1 or matching[0].get('status') != 'completed' or matching[0].get('conclusion') != 'success':
                errors.append(f'{workflow}: required job {name} did not succeed exactly once')
    return errors


def api(path):
    result = subprocess.run(['gh', 'api', '--paginate', '--slurp', path], check=True,
                            capture_output=True, text=True, encoding='utf-8')
    return json.loads(result.stdout)


def main():
    import os
    version, revision, ref = (os.environ[key] for key in ('VERSION', 'GITHUB_SHA', 'GITHUB_REF'))
    repo = os.environ['GITHUB_REPOSITORY']
    if repo != 'iokaio/munarium-matrix':
        raise ValueError('release must run in the Matrix repository')
    head = subprocess.run(['git', 'rev-parse', 'origin/main'], check=True, capture_output=True, text=True).stdout.strip()
    if revision != head:
        raise ValueError('dispatch commit is not the current main head')
    with Path('Cargo.toml').open('rb') as f:
        workspace_version = tomllib.load(f)['workspace']['package']['version']
    pages = api(f'repos/{repo}/actions/runs?head_sha={revision}&per_page=100')
    runs = [run for page in pages for run in page['workflow_runs']]
    jobs = {}
    for run in runs:
        if run.get('path', '').split('@', 1)[0].removeprefix('.github/workflows/') in REQUIRED and run.get('head_sha') == revision and run.get('event') == 'push' and run.get('head_branch') == 'main':
            pages = api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100&filter=latest")
            jobs[run['id']] = [job for page in pages for job in page['jobs']]
    errors = validate(version, revision, ref, workspace_version, runs, jobs)
    if errors:
        raise ValueError('; '.join(errors))
    print(json.dumps({'status': 'passed', 'revision': revision, 'version': version,
                      'workflow_runs': [r['id'] for r in runs if r['id'] in jobs]}))


if __name__ == '__main__':
    try:
        main()
    except (ValueError, KeyError, subprocess.CalledProcessError) as exc:
        print(f'release plan: {exc}', file=sys.stderr)
        sys.exit(1)
