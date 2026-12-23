# SPDX-License-Identifier: Apache-2.0
import unittest
from check_trivy_report import check


class TrivyReportTests(unittest.TestCase):
    def test_requires_expected_os_and_package_scan(self):
        good = {'Metadata': {'OS': {'Family': 'debian'}}, 'Results': [{'Class': 'os-pkgs', 'Type': 'debian',
                'Packages': [{'Name': n} for n in ('libc6', 'libgcc-s1', 'libstdc++6', 'ca-certificates')]}]}
        check(good, 'debian')
        for report in ({}, {'Metadata': {'OS': {'Family': 'debian'}}},
                       {'Metadata': {'OS': {'Family': 'debian'}}, 'Results': [{'Class': 'os-pkgs', 'Type': 'debian'}]},
                       {'Metadata': {'OS': {'Family': 'ubuntu'}}, 'Results': good['Results']}):
            with self.assertRaises(ValueError):
                check(report, 'debian')

    def test_rejects_findings(self):
        for finding in ('Vulnerabilities', 'Secrets'):
            report = {'Metadata': {'OS': {'Family': 'debian'}},
                      'Results': [{'Class': 'os-pkgs', 'Type': 'debian',
                                   'Packages': [{'Name': n} for n in ('libc6', 'libgcc-s1', 'libstdc++6', 'ca-certificates')],
                                   finding: [{'id': 'fixture'}]}]}
            with self.assertRaises(ValueError):
                check(report, 'debian')


if __name__ == '__main__':
    unittest.main()
