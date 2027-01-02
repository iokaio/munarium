# SPDX-License-Identifier: Apache-2.0
"""Guard against independently authored migrations sharing a SQLx version."""
import pathlib
import unittest

from boundaries import journal_kind_failures, migration_version_failures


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



class JournalKindsTests(unittest.TestCase):
    def test_writer_kinds_must_reach_current_trigger(self):
        writers = '''
        JournalRecord::new("verify", "ok");
        op_record("new_kind", request, via);
        manager(&state, &headers, "read_something");
        fn job_kind(job: &Job) -> &'static str {
            "new_job"
        }
        '''
        old = "CREATE FUNCTION matrix.audit_export_capture() AS $$ CASE WHEN kind IN ('verify','new_kind') THEN kind END $$;"
        new = "CREATE OR REPLACE FUNCTION matrix.audit_export_capture() AS $$ CASE WHEN kind IN ('verify') THEN kind END $$;"
        self.assertEqual(
            journal_kind_failures([writers], [old, new]),
            ["journal export misses kind new_job", "journal export misses kind new_kind",
             "journal export misses kind read_something"],
        )
        self.assertTrue(journal_kind_failures([writers], []))
        self.assertFalse(journal_kind_failures(['op_record("verify", rid, via)'], [new]))


if __name__ == "__main__":
    unittest.main()
