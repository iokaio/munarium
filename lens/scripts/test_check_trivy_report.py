# SPDX-License-Identifier: Apache-2.0
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import check_trivy_report as checker

ROOT = Path(__file__).resolve().parents[1]
RUNTIME = ('libc6', 'libgcc-s1', 'libstdc++6', 'ca-certificates')


def on(day):
    """Run with this UTC day as today."""
    class Clock(datetime):
        @classmethod
        def now(cls, tz=None):
            return datetime.fromisoformat(day + 'T23:59:59').replace(tzinfo=tz or timezone.utc)
    return patch.object(checker, 'datetime', Clock)


def scan(*findings, family='debian', **fields):
    return {'Metadata': {'OS': {'Family': family}}, 'Results': [
        {'Class': 'os-pkgs', 'Type': family, 'Packages': [{'Name': n} for n in RUNTIME], 'Vulnerabilities': list(findings), **fields}]}


def finding(**fields):
    return {'VulnerabilityID': 'CVE-2026-146838', 'PkgName': 'libc6', 'InstalledVersion': '2.36-9+deb12u15', 'Status': 'affected', **fields}


class TrivyReportTests(unittest.TestCase):
    def setUp(self):
        clock = on('2027-01-02')
        clock.start()
        self.addCleanup(clock.stop)

    def test_requires_expected_os_and_package_scan(self):
        self.assertEqual(checker.check(scan(), 'cpu'), [])
        self.assertEqual(checker.check(scan(family='ubuntu'), 'cuda'), [])
        for report in ({}, {'Metadata': {'OS': {'Family': 'debian'}}}, {**scan(), 'Results': None},
                       scan(Packages=[]), scan(family='ubuntu'), {**scan(), 'Metadata': {'OS': {'Family': 'ubuntu'}}}):
            with self.assertRaises(ValueError):
                checker.check(report, 'cpu')

    def test_accepts_only_the_approved_finding(self):
        self.assertEqual(checker.check(scan(finding(), finding()), 'cpu'), list(checker.EXCEPTIONS))
        refused = {
            'another finding': scan(finding(), finding(VulnerabilityID='CVE-2026-136270')),
            'another package': scan(finding(PkgName='libstdc++6')),
            'another version': scan(finding(InstalledVersion='2.36-9+deb12u14')),
            'a corrected package': scan(finding(FixedVersion='2.36-9+deb12u16')),
            'a secret': scan(finding(), Secrets=[{'RuleID': 'fixture'}]),
            'not a Debian package': {**scan(), 'Results': scan()['Results'] + [{'Class': 'lang-pkgs', 'Vulnerabilities': [finding()]}]},
        }
        for name, report in refused.items():
            with self.subTest(name), self.assertRaises(ValueError):
                checker.check(report, 'cpu')
        with self.assertRaisesRegex(ValueError, 'another image'):
            checker.check(scan(finding(), family='ubuntu'), 'cuda')

    def test_exception_ends(self):
        evidence = '\n'.join((checker.line(checker.EXCEPTIONS), 'exceptions=none', 'exceptions=none'))
        attempts = (lambda: checker.check(scan(finding()), 'cpu'), lambda: checker.recheck(evidence, ('cpu', 'cpu', 'cuda')))
        for day, valid in (('2026-12-31', False), ('2027-01-01', True), ('2027-03-31', True), ('2027-04-01', False)):
            for attempt in attempts:
                with self.subTest(day=day), on(day):
                    if valid:
                        attempt()
                    else:
                        with self.assertRaisesRegex(ValueError, 'not valid today'):
                            attempt()
        for field in checker.FIELDS - {'finding', 'package', 'version'}:
            entry = checker.EXCEPTIONS[0]
            for broken in ({**entry, field: ''}, {key: value for key, value in entry.items() if key != field}):
                with self.subTest(field=field), patch.object(checker, 'EXCEPTIONS', (broken,)), self.assertRaisesRegex(ValueError, 'incomplete'):
                    checker.check(scan(finding()), 'cpu')

    def test_evidence_names_the_exceptions_of_each_image(self):
        used, none = checker.line(checker.EXCEPTIONS), 'exceptions=none'
        for part in ('CVE-2026-146838', 'libc6 2.36-9+deb12u15', '2027-01-01', 'maintainer', '2027-03-31'):
            self.assertIn(part, used)
        images = ('cpu', 'cpu', 'cuda')
        checker.recheck('\n'.join(('checks=trivy', used, 'checks=trivy', used, none)), images)
        for lines in ((used, used), (used, used, none, none), (none, none, used), (used.replace('2027-03-31', '2028-03-31'), none, none), ('exceptions=', none, none)):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                checker.recheck('\n'.join(lines), images)

    def test_command_reports_or_stops(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'scan.json'
            for report, expected in ((scan(), 'exceptions=none'), (scan(finding()), checker.line(checker.EXCEPTIONS))):
                path.write_text(json.dumps(report), encoding='utf-8')
                with redirect_stdout(io.StringIO()) as output:
                    checker.main(['report', str(path), 'cpu'])
                self.assertEqual(output.getvalue(), expected + '\n')
            path.write_text(json.dumps(scan(finding(VulnerabilityID='CVE-2026-136270'))), encoding='utf-8')
            for arguments in (['report', str(path), 'cpu'], ['report', str(path), 'debian'], ['report', str(path)], ['report', str(path), 'cpu', 'cpu'], []):
                with self.subTest(arguments=arguments), self.assertRaises(SystemExit) as stop:
                    checker.main(arguments)
                self.assertTrue(stop.exception.code)

    def test_every_scan_of_the_release_is_checked(self):
        """Where the scan itself does not stop the release, the checker must follow at once."""
        lines = [line.strip() for line in (ROOT / '.github/workflows/release.yml').read_text(encoding='utf-8').splitlines()]
        scans = [i for i, line in enumerate(lines) if '/trivy" image ' in line]
        self.assertEqual(len(scans), 3)
        for i in scans:
            self.assertIn('--scanners vuln,secret --severity HIGH,CRITICAL', lines[i])
            self.assertNotIn('ignore', lines[i])
            report = lines[i].split('--output ')[1].split()[0]
            following = next(line for line in lines[i + 1:] if not line.startswith('#'))
            self.assertIn(f'check_trivy_report.py report {report} ', following)
            self.assertNotIn('||', following)
        self.assertEqual(sum(line.startswith('python3 scripts/check_trivy_report.py evidence ') and line.endswith(' cpu cpu cuda') for line in lines), 2)


if __name__ == '__main__':
    unittest.main()
