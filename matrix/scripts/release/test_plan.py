# SPDX-License-Identifier: Apache-2.0
import copy
import unittest

from plan import REQUIRED, validate


class PlanTests(unittest.TestCase):
    def setUp(self):
        self.sha = 'a' * 40
        self.runs = []
        self.jobs = {}
        for i, (workflow, names) in enumerate(REQUIRED.items(), 1):
            self.runs.append({'id': i, 'path': '.github/workflows/' + workflow,
                              'head_sha': self.sha, 'head_branch': 'main', 'event': 'push',
                              'status': 'completed', 'conclusion': 'success'})
            self.jobs[i] = [{'name': name, 'status': 'completed', 'conclusion': 'success'} for name in names]

    def check(self, version='1.5.0', ref='refs/heads/main'):
        return validate(version, self.sha, ref, '1.5.0', self.runs, self.jobs)

    def test_passing(self):
        self.assertEqual(self.check(), [])

    def test_path_with_ref_suffix(self):
        self.runs[0]["path"] += "@main"
        self.assertEqual(self.check(), [])

    def test_bad_input(self):
        for version in ('1.5.1', '01.5.0', '1.5.0;id', '1.5'):
            self.assertTrue(self.check(version))
        self.assertTrue(self.check(ref='refs/heads/feature'))

    def test_fails_closed_on_missing_failed_or_other_source(self):
        self.jobs[1].pop()
        self.assertTrue(self.check())
        self.setUp()
        self.runs[0]['head_sha'] = 'b' * 40
        self.assertTrue(self.check())
        self.setUp()
        later = copy.copy(self.runs[0]); later.update(id=10, conclusion='failure')
        self.runs.append(later)
        self.assertTrue(self.check())
        self.setUp()
        self.jobs[1][0]['conclusion'] = 'skipped'
        self.assertTrue(self.check())

    def test_duplicate_job_is_rejected(self):
        self.jobs[1].append(self.jobs[1][0])
        self.assertTrue(self.check())


if __name__ == '__main__':
    unittest.main()
