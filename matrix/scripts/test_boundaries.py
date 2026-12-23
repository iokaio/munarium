# SPDX-License-Identifier: Apache-2.0
"""Guard against independently authored migrations sharing a SQLx version."""
import pathlib
import unittest

from boundaries import migration_version_failures


class MigrationVersionTests(unittest.TestCase):
    def test_distinct_versions_pass(self):
        paths = [pathlib.Path("0011_folder.sql"), pathlib.Path("0012_query.sql")]
        self.assertEqual(migration_version_failures(paths), [])

    def test_equal_numeric_versions_fail_even_with_different_padding(self):
        paths = [pathlib.Path("0011_folder.sql"), pathlib.Path("11_query.sql")]
        findings = migration_version_failures(paths)
        self.assertEqual(len(findings), 1)
        self.assertIn("duplicate migration version 11", findings[0])
        self.assertIn("0011_folder.sql", findings[0])
        self.assertIn("11_query.sql", findings[0])


if __name__ == "__main__":
    unittest.main()
