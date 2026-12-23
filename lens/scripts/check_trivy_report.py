# SPDX-License-Identifier: Apache-2.0
"""Reject a Trivy report that did not scan the expected OS packages."""
import json
import sys
from pathlib import Path


def check(report, family):
    if report.get('Metadata', {}).get('OS', {}).get('Family') != family:
        raise ValueError('Trivy did not identify the expected operating system')
    results = report.get('Results', [])
    os_results = [r for r in results if r.get('Class') == 'os-pkgs' and r.get('Type') == family]
    if not os_results:
        raise ValueError('Trivy did not scan operating system packages')
    packages = {p.get('Name') for r in os_results for p in r.get('Packages', [])}
    required = {'libc6', 'libgcc-s1', 'libstdc++6', 'ca-certificates'}
    if not required <= packages:
        raise ValueError('Trivy did not inventory the required runtime packages')
    if any(r.get('Vulnerabilities') or r.get('Secrets') for r in results):
        raise ValueError('Trivy reported findings')


if __name__ == '__main__':
    if len(sys.argv) != 3:
        raise SystemExit('usage: check_trivy_report.py REPORT debian|ubuntu')
    if sys.argv[2] not in ('debian', 'ubuntu'):
        raise SystemExit('unsupported OS family')
    check(json.loads(Path(sys.argv[1]).read_text(encoding='utf-8')), sys.argv[2])
    print('Trivy scanned the expected OS packages with no findings')
