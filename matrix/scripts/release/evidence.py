# SPDX-License-Identifier: Apache-2.0
"""Validate the complete release evidence before credentials are available."""
import hashlib
import json
import re
import sys
from pathlib import Path

CHECKS = {'readiness and version', 'authentication and metrics', 'asset apply and read',
          'restart persistence', 'packaged CLI', 'distroless nonroot'}


def validate(audit, receipts, archive_digest, source):
    errors = []
    if not re.fullmatch(r'[0-9a-f]{40}', str(audit.get('revision', ''))) or not re.fullmatch(r'sha256:[0-9a-f]{64}', str(audit.get('digest', ''))) or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', str(audit.get('version', ''))):
        errors.append('audit lacks release identity')
    if audit.get('status') != 'passed' or audit.get('archive_sha256') != archive_digest:
        errors.append('archive does not match a passing audit')
    if set(audit.get('platforms', {})) != {'amd64', 'arm64'}:
        errors.append('audit must cover both platforms')
    if source.get('status') != 'passed' or source.get('revision') != audit.get('revision') or source.get('version') != audit.get('version') or not source.get('workflow_runs'):
        errors.append('source CI evidence does not match audit')
    for arch in ('amd64', 'arm64'):
        platform = audit.get('platforms', {}).get(arch, {})
        if not re.fullmatch(r'sha256:[0-9a-f]{64}', str(platform.get('config', ''))):
            errors.append(f'{arch}: invalid config digest')
        for kind in ('container', 'scan'):
            result = receipts.get((arch, kind), {})
            if (result.get('status') != 'passed' or result.get('revision') != audit.get('revision')
                    or result.get('digest') != audit.get('digest') or result.get('architecture') != arch
                    or result.get('config') != platform.get('config')):
                errors.append(f'{arch} {kind}: missing or mismatched evidence')
            if kind == 'container' and (len(result.get('checks', [])) != len(CHECKS) or set(result.get('checks', [])) != CHECKS):
                errors.append(f'{arch}: incomplete container checks')
            if kind == 'scan' and set(result.get('scanners', [])) != {'vuln', 'secret'}:
                errors.append(f'{arch}: incomplete security scan')
    return errors


def main():
    archive, folder = Path(sys.argv[1]), Path(sys.argv[2])
    audit = json.loads((folder / 'audit.json').read_text(encoding='utf-8'))
    receipts = {(arch, kind): json.loads((folder / f'{kind}-{arch}.json').read_text(encoding='utf-8'))
                for arch in ('amd64', 'arm64') for kind in ('container', 'scan')}
    with archive.open('rb') as f:
        checksum = hashlib.file_digest(f, 'sha256').hexdigest()
    source = json.loads((folder / 'source-ci.json').read_text(encoding='utf-8'))
    errors = validate(audit, receipts, checksum, source)
    if errors:
        raise ValueError('; '.join(errors))
    print(json.dumps({'status': 'passed', 'digest': audit['digest'], 'revision': audit['revision'], 'version': audit['version'], 'archive_sha256': checksum}))


if __name__ == '__main__':
    main()
