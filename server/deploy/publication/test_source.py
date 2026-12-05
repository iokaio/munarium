# SPDX-License-Identifier: Apache-2.0
import unittest

from source import REQUIRED, validate_checks


class SourceTest(unittest.TestCase):
    def setUp(self):
        self.revision = 'a' * 40
        self.runs = [{'name': name, 'head_sha': self.revision, 'id': i + 1,
                      'app': {'slug': 'github-actions'}, 'check_suite': {'head_branch': 'main'},
                      'status': 'completed', 'conclusion': 'success', 'html_url': 'https://example.invalid/check'}
                     for i, name in enumerate(REQUIRED)]

    def test_green(self):
        self.assertEqual(len(validate_checks(self.runs, self.revision)), len(REQUIRED))

    def test_missing_wrong_revision_and_later_failure(self):
        with self.assertRaises(ValueError):
            validate_checks(self.runs[:-1], self.revision)
        with self.assertRaises(ValueError):
            validate_checks(self.runs, 'b' * 40)
        later = dict(self.runs[0], id=999, conclusion='failure')
        with self.assertRaises(ValueError):
            validate_checks(self.runs + [later], self.revision)

    def test_untrusted_app_or_non_main_not_accepted(self):
        for field, value in [('app', {'slug': 'other'}), ('check_suite', {'head_branch': 'branch'})]:
            altered = [dict(run) for run in self.runs]
            altered[0][field] = value
            with self.assertRaises(ValueError):
                validate_checks(altered, self.revision)


if __name__ == '__main__':
    unittest.main()
