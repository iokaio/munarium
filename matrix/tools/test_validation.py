# SPDX-License-Identifier: Apache-2.0
"""Offline controls for Matrix's receipt adapter; no Docker or service required."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
PWSH = shutil.which("pwsh")


@unittest.skipUnless(PWSH, "PowerShell 7 unavailable")
class MatrixRunnerTests(unittest.TestCase):
    def run_fixture(self, body, expected):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = root / "fixture.ps1"
            shared = str(ROOT / "tools/validation.ps1").replace("'", "''")
            adapter = str(ROOT / "tools/validation-tiers.ps1").replace("'", "''")
            script.write_text(
                f"$ErrorActionPreference='Stop'\n. '{shared}'\n. '{adapter}'\n"
                "function Get-ValidationSource { return @{commit='fixture';sha256='same';inputs=@()} }\n"
                "New-ValidationRun 'matrix.fixture' $PSScriptRoot (Join-Path $PSScriptRoot 'receipt.json')\n"
                + body + "\nexit (Invoke-ValidationRun)\n", encoding="utf-8"
            )
            caller = root / "caller.ps1"
            caller.write_text(
                "& (Join-Path $PSScriptRoot 'fixture.ps1')\nexit $LASTEXITCODE\n",
                encoding="utf-8",
            )
            result = subprocess.run(
                [PWSH, "-NoProfile", "-File", str(caller)],
                capture_output=True,
                text=True,
                timeout=45,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
            return json.loads((root / "receipt.json").read_text())

    def test_postgres_image_check_inspects_the_exact_digest(self):
        receipt = self.run_fixture("""
function Invoke-ValidationCommand {
    param($Executable, $Arguments, [switch]$Capture)
    if ($Executable -ne 'docker' -or $Arguments[0] -ne 'image' -or
        $Arguments[1] -ne 'inspect' -or $Arguments[2] -ne 'fixture@sha256:requested') {
        throw 'wrong image lookup'
    }
    return ('sha256:' + ('a' * 64))
}
Add-ValidationStep 'image' { Assert-MatrixValidationImage 'fixture@sha256:requested' }
""", 0)
        self.assertEqual(receipt["steps"][0]["outcome"], "passed")

    def test_missing_postgres_image_remains_incomplete(self):
        receipt = self.run_fixture("""
function Invoke-ValidationCommand { throw 'image unavailable' }
Add-ValidationStep 'image' { Assert-MatrixValidationImage 'fixture@sha256:missing' }
""", 3)
        self.assertEqual(receipt["steps"][0]["reason"], "missing_image")

    def test_postgres_preflight_inspects_the_exact_digest(self):
        image = "fictional/image:tag@sha256:" + "b" * 64
        for status, output, exit_code, reason in [
            (0, "sha256:" + "a" * 64, 0, "completed"),
            (1, "", 3, "missing_image"),
            (0, "not-an-image-id", 1, "malformed_output"),
        ]:
            with self.subTest(status=status, output=output):
                receipt = self.run_fixture(f"""
function Invoke-ValidationCommand {{
    param($Executable, $Arguments, [switch]$Capture, $AcceptExitCodes)
    if ($Executable -ne 'docker' -or $Arguments[0] -ne 'image' -or
        $Arguments[1] -ne 'inspect' -or $Arguments[2] -ne '{image}' -or
        $Arguments[3] -ne '--format' -or $Arguments[4] -ne '{{{{.Id}}}}' -or
        -not $Capture -or 1 -notin $AcceptExitCodes) {{ throw 'wrong image check' }}
    $script:Validation.Current.commands += @{{exit_code={status}}}
    if ('{output}') {{ return '{output}' }}
}}
Add-ValidationStep 'image' {{ Assert-MatrixLocalImage '{image}' }}
""", exit_code)
                self.assertEqual(receipt["steps"][0]["reason"], reason)

    def test_missing_selected_environment_is_incomplete_not_passed(self):
        receipt = self.run_fixture("""
Add-ValidationStep 'required' {
    Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_FIXTURE=$null} {
        Assert-MatrixEnvironment @('MUNARIUM_MATRIX_TEST_FIXTURE')
    }
}
Add-ValidationStep 'dependent' { throw 'must not run' } -DependsOn required
""", 3)
        self.assertEqual(receipt["steps"][0]["reason"], "missing_environment")
        self.assertEqual(receipt["steps"][1]["reason"], "dependency_not_passed")

    def summary_fixture(self, text, expected):
        safe = text.replace("'", "''")
        return self.run_fixture(f"""
function Invoke-ValidationCommand {{
    $script:Validation.Current.commands += @{{raw_local_log='fixture.log';exit_code=0;accepted_exit_codes=@(0)}}
    [IO.File]::WriteAllText((Join-Path $script:Validation.Directory 'fixture.log'), '{safe}')
    return '{safe}'
}}
Add-ValidationStep 'tests' {{ Invoke-MatrixTests @('test') }}
""", expected)

    def test_early_return_and_empty_harness_are_not_success(self):
        receipt = self.summary_fixture("SKIPPED: fixture unavailable\ntest result: ok. 1 passed; 0 failed; 0 ignored;", 3)
        self.assertEqual(receipt["steps"][0]["reason"], "missing_environment")
        receipt = self.summary_fixture("test result: ok. 0 passed; 0 failed; 12 ignored;", 1)
        self.assertEqual(receipt["steps"][0]["reason"], "semantic_failure")

    def test_real_summary_retains_ignored_count(self):
        receipt = self.summary_fixture("test result: ok. 12 passed; 0 failed; 3 ignored;", 0)
        self.assertEqual(receipt["steps"][0]["test_summary"], {"passed": 12, "failed": 0, "ignored": 3})

    def test_postgres_preflight_inspects_the_exact_digest(self):
        image = "fictional/image:tag@sha256:" + "b" * 64
        for status, output, exit_code, reason in [
            (0, "sha256:" + "a" * 64, 0, "completed"),
            (1, "", 3, "missing_image"),
            (0, "not-an-image-id", 1, "malformed_output"),
        ]:
            with self.subTest(status=status, output=output):
                receipt = self.run_fixture(f"""
function Invoke-ValidationCommand {{
    param($Executable, $Arguments, [switch]$Capture)
    if ($Executable -ne 'docker' -or $Arguments[0] -ne 'image' -or
        $Arguments[1] -ne 'inspect' -or $Arguments[2] -ne '{image}' -or
        $Arguments[3] -ne '--format' -or $Arguments[4] -ne '{{{{.Id}}}}' -or
        -not $Capture) {{ throw 'wrong image check' }}
    if ({status} -ne 0) {{ throw 'missing image' }}
    if ('{output}') {{ return '{output}' }}
}}
Add-ValidationStep 'image' {{ Assert-MatrixValidationImage '{image}' }}
""", exit_code)
                self.assertEqual(receipt["steps"][0]["reason"], reason)

    def test_pinned_index_digest_is_checked_against_repository_digests(self):
        self.run_fixture("""
Add-ValidationStep 'digest' {
    $image = 'pgvector/pgvector:pg16@sha256:fixture'
    if (-not (Test-MatrixPinnedImage $image @('pgvector/pgvector@sha256:fixture'))) { throw 'index digest rejected' }
    if (Test-MatrixPinnedImage $image @('pgvector/pgvector@sha256:other')) { throw 'wrong digest accepted' }
}
""", 0)

    @unittest.skipUnless(shutil.which("cargo"), "Cargo unavailable for prerequisite resolution")
    def test_registered_steps_keep_arguments_and_shared_database(self):
        receipt = self.run_fixture("""
function Invoke-ValidationCommand {
    param($Executable,$Arguments)
    if (-not $Arguments.Count) { throw 'lost arguments' }
    $script:Validation.Current['fixture_arguments'] = @($Arguments)
}
function Invoke-MatrixTests {
    param($Arguments)
    if ($Arguments -contains '--ignored') {
        if ($Arguments -contains 'reports::') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost report database' }
            $script:Validation.Current['fixture_filter'] = 'reports::'
            $script:Validation.Current['fixture_arguments'] = @($Arguments)
            return
        }
        if ($Arguments -contains 'query_document') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost query-document database' }
            $script:Validation.Current['fixture_filter'] = 'query_document'
            $script:Validation.Current['fixture_arguments'] = @($Arguments)
            return
        }
        if ($Arguments -contains 'refusal_journal') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost refusal database' }
            $script:Validation.Current['fixture_filter'] = 'refusal_journal'
            return
        }
        if ($Arguments -contains 'class_connections_use_their_own_postgres_principals') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost class database' }
            $script:Validation.Current['fixture_filter'] = 'class_connections_use_their_own_postgres_principals'
            return
        }
        if ($Arguments -contains 'operator_writes_are_journaled_as_the_operator') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost operator database' }
            $script:Validation.Current['fixture_filter'] = 'operator_writes_are_journaled_as_the_operator'
            return
        }
        if ($Arguments -contains 'management::tests::') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost management database' }
            $script:Validation.Current['fixture_filter'] = 'management::tests::'
            $script:Validation.Current['fixture_arguments'] = @($Arguments)
            return
        }
        if ($Arguments -contains 'class_state_backfills_once_and_keeps_checkpoints_separate') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost class database' }
            $script:Validation.Current['fixture_filter'] = 'class_state_backfills_once_and_keeps_checkpoints_separate'
            return
        }
        if ($Arguments -contains 'two_classes_use_their_own_rows_and_evidence') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost class database' }
            $script:Validation.Current['fixture_filter'] = 'two_classes_use_their_own_rows_and_evidence'
            return
        }
        if ($Arguments -contains 'classes_tied_at_the_highest_level_are_refused_before_the_source_is_reached') {
            if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost class database' }
            $script:Validation.Current['fixture_filter'] = 'classes_tied_at_the_highest_level_are_refused_before_the_source_is_reached'
            return
        }
        $documentFilter = $Arguments | Where-Object { $_ -in @('document_sync', 'document_sources::confluence_oauth::') }
        if ($documentFilter) {
            if ($env:MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost document database' }
            $script:Validation.Current['fixture_filter'] = $documentFilter
            $script:Validation.Current['fixture_arguments'] = @($Arguments)
            return
        }
        if ($env:MUNARIUM_MATRIX_TEST_DATABASE_URL -ne 'fictional-database') { throw 'lost shared state' }
        $queryFilter = $Arguments | Where-Object { $_ -eq 'changed_fingerprint_reverifies_and_failed_result_blocks_execution' }
        if ($queryFilter) {
            $script:Validation.Current['fixture_filter'] = $queryFilter
            $script:Validation.Current['fixture_arguments'] = @($Arguments)
            return
        }
        $script:Validation.Current['fixture_filter'] = $Arguments[3]
    }
}
function Start-MatrixValidationPostgres { $script:Validation.DatabaseUrl='fictional-database' }
$contract = Join-Path $PSScriptRoot 'vendored-contract'
[void][IO.Directory]::CreateDirectory($contract)
[IO.File]::WriteAllText((Join-Path $contract 'contract.lock'), '{}')
$env:MUNARIUM_SERVER_CONTRACT_DIR = $contract
Add-MatrixValidationTiers $true $false $false $false $false
# Stub setup has no Docker prerequisite; this fixture never calls Docker.
($script:Validation.Receipt.steps | Where-Object id -eq 'matrix.postgres.setup').prerequisites=@()
""", 0)
        steps = {step["id"]: step for step in receipt["steps"]}
        self.assertEqual(steps["matrix.boundaries"]["fixture_arguments"], ["scripts/boundaries.py"])
        self.assertEqual(steps["matrix.notices"]["fixture_arguments"], [
            "scripts/third_party_notices.py", "--check", "--cargo-target", "x86_64-unknown-linux-musl",
        ])
        drift_args = steps["matrix.publisher-drift"]["fixture_arguments"]
        self.assertEqual(drift_args[:2], ["contract/publish.py", "--check"])
        self.assertEqual(Path(drift_args[2]).name, "vendored-contract")
        filters = [s["fixture_filter"] for s in receipt["steps"] if "fixture_filter" in s]
        self.assertEqual(filters, [
            "scenarios::postgres::", "scenarios::cdc::",
            "reports::",
            "query_document",
            "operator_writes_are_journaled_as_the_operator",
            "refusal_journal",
            "management::tests::",
            "class_connections_use_their_own_postgres_principals",
            "class_state_backfills_once_and_keeps_checkpoints_separate",
            "two_classes_use_their_own_rows_and_evidence",
            "classes_tied_at_the_highest_level_are_refused_before_the_source_is_reached",
            "document_sync",
            "document_sources::confluence_oauth::",
            "changed_fingerprint_reverifies_and_failed_result_blocks_execution",
        ])
        self.assertEqual(steps["matrix.management-reads"]["fixture_arguments"], [
            "test", "-p", "munarium-matrix-server", "--lib",
            "management::tests::", "--", "--ignored",
        ])
        self.assertEqual(steps["matrix.confluence-oauth"]["fixture_arguments"], [
            "test", "-p", "munarium-matrix-server", "--lib",
            "document_sources::confluence_oauth::", "--", "--ignored", "--test-threads=1",
        ])
        self.assertEqual(steps["matrix.query-reverification"]["fixture_arguments"], [
            "test", "-p", "munarium-matrix-server", "--lib",
            "changed_fingerprint_reverifies_and_failed_result_blocks_execution", "--", "--ignored",
        ])
        self.assertEqual(steps["matrix.report-queries"]["fixture_arguments"], [
            "test", "-p", "munarium-matrix-store", "--lib", "reports::", "--", "--ignored",
        ])


if __name__ == "__main__":
    unittest.main()
