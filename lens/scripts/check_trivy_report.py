# SPDX-License-Identifier: Apache-2.0
"""Check a Trivy report of a Lens image and name the exceptions that it needs.

The report keeps every finding. A finding stops the release unless the
maintainer accepted exactly this finding, in this package, version and image,
and the last day has not passed. A secret always stops it.
"""
import json
import sys
from datetime import date, datetime, timezone
from pathlib import Path

FAMILIES = {'cpu': 'debian', 'cuda': 'ubuntu'}
# Accepted findings, each through its last day (UTC). A corrected package ends an
# exception too. Never extend a date or change a version without the
# maintainer's decision.
EXCEPTIONS = ({
    'finding': 'CVE-2026-146838', 'package': 'libc6', 'version': '2.36-9+deb12u15', 'image': 'cpu',
    'reason': 'Debian 12 has no corrected package. The defect needs a locale with the character set CP1255, and the image contains no locale.',
    'approved_by': 'maintainer', 'approved': '2027-01-01', 'last_day': '2027-03-31',
},)
FIELDS = frozenset(EXCEPTIONS[0])


def check_valid(exception, image):
    if set(exception) != FIELDS or not all(isinstance(value, str) and value for value in exception.values()):
        raise ValueError('incomplete scan exception')
    if exception['image'] != image:
        raise ValueError('scan exception for another image')
    today = datetime.now(timezone.utc).date()
    if not date.fromisoformat(exception['approved']) <= today <= date.fromisoformat(exception['last_day']):
        raise ValueError(f'the scan exception for {exception["finding"]} is not valid today')


def check(report, image):
    """Return the exceptions that this report needs. Refuse every other finding."""
    family = FAMILIES[image]
    if report.get('Metadata', {}).get('OS', {}).get('Family') != family:
        raise ValueError('Trivy did not identify the expected operating system')
    results = report.get('Results') or []
    os_results = [r for r in results if r.get('Class') == 'os-pkgs' and r.get('Type') == family]
    if not os_results:
        raise ValueError('Trivy did not scan operating system packages')
    packages = {p.get('Name') for r in os_results for p in r.get('Packages', [])}
    required = {'libc6', 'libgcc-s1', 'libstdc++6', 'ca-certificates'}
    if not required <= packages:
        raise ValueError('Trivy did not inventory the required runtime packages')
    used = []
    for result in results:
        if result.get('Secrets'):
            raise ValueError('Trivy reported a secret')
        for item in result.get('Vulnerabilities') or []:
            found = item.get('VulnerabilityID'), item.get('PkgName'), item.get('InstalledVersion')
            match = [e for e in EXCEPTIONS if (e.get('finding'), e.get('package'), e.get('version')) == found]
            if len(match) != 1 or result not in os_results or item.get('FixedVersion'):
                raise ValueError('Trivy reported ' + ' '.join(map(str, found)))
            check_valid(match[0], image)
            if match[0] not in used:
                used.append(match[0])
    return used


def describe(exception):
    return ('{finding} in {package} {version}, approved {approved} by the {approved_by}, '
            'last day {last_day}').format_map(exception)


def line(exceptions):
    """The line of the release evidence that names the used exceptions."""
    return 'exceptions=' + ('; '.join(map(describe, exceptions)) or 'none')


def recheck(evidence, images):
    """Check the joined evidence of these images again before they are published."""
    lines = [text.removeprefix('exceptions=') for text in evidence.splitlines() if text.startswith('exceptions=')]
    if len(lines) != len(images):
        raise ValueError('the evidence must name the scan exceptions of each image')
    for text, image in zip(lines, images):
        for used in [] if text == 'none' else text.split('; '):
            match = [e for e in EXCEPTIONS if describe(e) == used]
            if len(match) != 1:
                raise ValueError('unknown scan exception in the evidence')
            check_valid(match[0], image)


def main(arguments):
    mode, path, *images = arguments if len(arguments) > 2 else (None, None)
    if mode not in ('report', 'evidence') or not set(images) <= set(FAMILIES) or (mode == 'report' and len(images) != 1):
        raise SystemExit('usage: check_trivy_report.py report FILE cpu|cuda\n       check_trivy_report.py evidence FILE cpu|cuda...')
    content = Path(path).read_text(encoding='utf-8')
    try:
        if mode == 'report':
            print(line(check(json.loads(content), images[0])))
        else:
            recheck(content, images)
    except ValueError as error:
        raise SystemExit(f'check_trivy_report: {error}') from None


if __name__ == '__main__':
    main(sys.argv[1:])
