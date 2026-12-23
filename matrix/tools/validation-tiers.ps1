# SPDX-License-Identifier: Apache-2.0
# Uses the shared execution contract; no work runs when dot-sourced.
function Assert-MatrixEnvironment {
    param([string[]]$Names)
    foreach ($name in $Names) {
        if ([string]::IsNullOrWhiteSpace([Environment]::GetEnvironmentVariable($name))) { throw 'missing_environment' }
    }
}

function Invoke-MatrixTests {
    param([string[]]$Arguments)
    $output = (Invoke-ValidationCommand cargo $Arguments -Capture) -join "`n"
    $log = Join-Path $script:Validation.Directory $script:Validation.Current.commands[-1].raw_local_log
    if ((Get-Content -LiteralPath $log -Raw) -match '(?im)^\s*(SKIPPED:|unavailable:)') { throw 'missing_environment' }
    $summaries = [regex]::Matches($output, '(?m)^test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;')
    if ($summaries.Count -eq 0) { throw 'malformed_output' }
    $passed = 0L; $failed = 0L; $ignored = 0L
    foreach ($summary in $summaries) {
        $passed += [long]$summary.Groups[1].Value
        $failed += [long]$summary.Groups[2].Value
        $ignored += [long]$summary.Groups[3].Value
    }
    if ($passed -eq 0 -or $failed -ne 0) { throw 'semantic_failure' }
    $script:Validation.Current['test_summary'] = @{ passed=$passed; failed=$failed; ignored=$ignored }
    Write-Host "Matrix: $passed passed; $ignored ignored (not executed)."
}

function Assert-MatrixLocalImage {
    param([string]$Image)
    # Inspect the exact digest reference without pulling an image.
    $ids = @(Invoke-ValidationCommand docker @('image','inspect',$Image,'--format','{{.Id}}') -Capture -AcceptExitCodes @(0,1))
    if ($script:Validation.Current.commands[-1].exit_code -ne 0) { throw 'missing_image' }
    if ($ids.Count -ne 1 -or $ids[0] -notmatch '^sha256:[a-f0-9]{64}$') { throw 'malformed_output' }
}

function Test-MatrixPinnedImage {
    param([string]$Image, [string[]]$RepoDigests)
    return (($Image -replace ':pg16@','@') -in $RepoDigests)
}

function Assert-MatrixValidationImage([string]$image) {
    # Inspect the exact digest reference. Docker Desktop's image list can show
    # a platform manifest digest instead of the pinned multi-platform digest.
    try { $imageId = (Invoke-ValidationCommand docker @('image','inspect',$image,'--format','{{.Id}}') -Capture) -join '' }
    catch { throw 'missing_image' }
    if ($imageId -notmatch '^sha256:[a-f0-9]{64}$') { throw 'malformed_output' }
}

function Test-MatrixPinnedImage {
    param([string]$Image, [string[]]$RepoDigests)
    return (($Image -replace ':pg16@','@') -in $RepoDigests)
}

function Start-MatrixValidationPostgres {
    $image = 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b'
    Invoke-ValidationCommand docker @('info','--format','{{.ServerVersion}}')
    Assert-MatrixLocalImage $image
    # Copy only tracked public fixture SQL; never mount a local untracked addition.
    $fixture = Join-Path $script:Validation.Directory 'matrix-sql'
    [void][IO.Directory]::CreateDirectory($fixture)
    $paths = @(Invoke-ValidationCommand git @('-C',$script:Validation.Root,'ls-files','fixtures/t0/sql/*.sql') -Capture)
    if ($paths.Count -eq 0) { throw 'malformed_output' }
    foreach ($path in $paths) {
        if ($path -notmatch '^fixtures/t0/sql/[^/]+\.sql$') { throw 'malformed_output' }
        Copy-Item -LiteralPath (Join-Path $script:Validation.Root $path) -Destination $fixture
    }
    $prefix = $env:MUNARIUM_MATRIX_VALIDATION_CONTAINER_PREFIX
    if (-not $prefix) { $prefix = 'munarium-matrix-validation-' }
    if ($prefix -cnotmatch '^[a-z0-9][a-z0-9-]*-$') { throw 'malformed_input' }
    $name = $prefix + $script:Validation.Receipt.run_id
    $port = if ($script:MatrixValidationPostgresPort) { $script:MatrixValidationPostgresPort } else { '' }
    $id = (Invoke-ValidationCommand docker @('create','--rm','--name',$name,'--label',"munarium.validation=$name",'--publish',"127.0.0.1:${port}:5432",'--mount',"type=bind,source=$fixture,target=/docker-entrypoint-initdb.d,readonly",'-e','POSTGRES_USER=matrix','-e','POSTGRES_PASSWORD=matrix-dev','-e','POSTGRES_DB=matrix',$image,'postgres','-c','wal_level=logical') -Capture) -join ''
    if ($id -notmatch '^[a-f0-9]{64}$') { throw 'malformed_output' }
    $script:Validation.Container = $id
    $script:Validation.Receipt.resources += [ordered]@{kind='container'; id=$id; name=$name; cleanup='pending'}
    Save-ValidationReceipt
    Invoke-ValidationCommand docker @('start',$id)
    $binding = (Invoke-ValidationCommand docker @('port',$id,'5432/tcp') -Capture) -join ''
    if ($binding -notmatch '^127\.0\.0\.1:(\d+)$' -or ($port -and [int]$Matches[1] -ne $port)) { throw 'malformed_output' }
    $script:Validation.DatabaseUrl = "postgres://matrix_owner:matrix-owner-dev@127.0.0.1:$($Matches[1])/matrix"
    foreach ($i in 1..90) {
        $rows = (Invoke-ValidationCommand docker @('exec','-e','PGPASSWORD=matrix-dev',$id,'psql','-h','127.0.0.1','-U','matrix','-d','matrix','-tAc',"SELECT count(*) FROM pg_publication WHERE pubname LIKE 'munarium_matrix_%'") -Capture -AcceptExitCodes @(0,1,2)) -join ''
        if ($script:Validation.Current.commands[-1].exit_code -eq 0 -and "$rows".Trim() -match '^[1-9][0-9]*$') { return }
        Start-Sleep -Seconds 1
    }
    throw 'readiness_timeout'
}

function Invoke-MatrixPostgresTests {
    param([string]$Filter)
    Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl; MUNARIUM_MATRIX_TEST_HTTP=$null} {
        Invoke-MatrixTests @('test','-p','munarium-matrix-conformance',$Filter,'--','--ignored','--nocapture')
    }
}

function Add-MatrixValidationTiers {
    param([bool]$Postgres, [bool]$BlackBox, [bool]$Gates, [bool]$MySql, [int]$PostgresPort)
    $script:MatrixValidationPostgresPort = $PostgresPort
    $script:MatrixPython = 'munarium-unavailable-python'
    foreach ($candidate in 'py','python3','python') {
        if (-not (Get-Command $candidate -ErrorAction SilentlyContinue)) { continue }
        try { & $candidate --version *> $null; if ($LASTEXITCODE -eq 0) { $script:MatrixPython=$candidate; break } } catch { }
    }
    if ($Gates) {
        Add-ValidationStep 'matrix.fmt' { Invoke-ValidationCommand cargo @('fmt','--all','--','--check') } -Requires cargo
        Add-ValidationStep 'matrix.clippy' { Invoke-ValidationCommand cargo @('clippy','--workspace','--all-targets','--','-D','warnings') } -Requires cargo
    }
    Add-ValidationStep 'matrix.workspace' {
        $values = @{}
        foreach ($entry in Get-ChildItem Env:MUNARIUM_MATRIX_TEST_*) { $values[$entry.Name]=$null }
        Invoke-ValidationEnvironment $values { Invoke-MatrixTests @('test','--workspace','--','--nocapture') }
    } -Requires cargo
    $pythonChecks = [ordered]@{
        'matrix.boundaries' = @('scripts/boundaries.py')
        'matrix.examples' = @('contract/validate_examples.py')
        'matrix.publisher-self-test' = @('contract/publish.py','--self-test')
        'matrix.license' = @('check_license.py')
        'matrix.notices' = @('scripts/third_party_notices.py','--check','--cargo-target','x86_64-unknown-linux-musl')
        'matrix.doclint' = @('scripts/doclint.py')
    }
    # The Server's vendored cut of contract/ lives in iokaio/munarium, which
    # re-vendors from a published Matrix release rather than in the same change.
    # Compare against it when a checkout is at hand (MUNARIUM_SERVER_CONTRACT_DIR,
    # or the sibling ../munarium); otherwise record the check as not requested.
    $serverContract = if ($env:MUNARIUM_SERVER_CONTRACT_DIR) { $env:MUNARIUM_SERVER_CONTRACT_DIR }
        else { Join-Path $script:Validation.Root '../munarium/server/contract/matrix' }
    if (Test-Path -LiteralPath (Join-Path $serverContract 'contract.lock') -PathType Leaf) {
        $pythonChecks['matrix.publisher-drift'] = @('contract/publish.py','--check',[IO.Path]::GetFullPath($serverContract))
    } else {
        $script:Validation.Receipt.not_requested += 'publisher-drift'
    }
    # Keep each body in the runner's script scope so it can resolve the
    # command helper even when the entry point is invoked by another script.
    $script:Validation['PythonChecks'] = $pythonChecks
    foreach ($id in $pythonChecks.Keys) {
        Add-ValidationStep $id {
            Invoke-ValidationCommand $script:MatrixPython $script:Validation.PythonChecks[$script:Validation.Current.id]
        } -Requires $script:MatrixPython
    }
    Add-ValidationStep 'matrix.runner-controls' {
        Invoke-ValidationCommand $script:MatrixPython @('-m','unittest','discover','-s','tools','-p','test_validation.py')
    } -Requires @($script:MatrixPython, 'pwsh')
    Add-ValidationStep 'matrix.openapi' { Invoke-ValidationCommand cargo @('run','-q','-p','munarium-matrix-server','--bin','munarium-matrix','--','openapi','--check','docs/api/openapi.json') } -Requires cargo
    if ($Postgres -or $BlackBox) {
        if ($BlackBox) {
            Add-ValidationStep 'matrix.postgres.setup' {
                Assert-MatrixEnvironment @('MUNARIUM_MATRIX_TEST_DATABASE_URL')
                $script:Validation.DatabaseUrl = $env:MUNARIUM_MATRIX_TEST_DATABASE_URL
            }
        } else {
            Add-ValidationStep 'matrix.postgres.setup' { Start-MatrixValidationPostgres } -Requires docker
        }
        Add-ValidationStep 'matrix.postgres' { Invoke-MatrixPostgresTests 'scenarios::postgres::' } -Requires cargo -DependsOn 'matrix.postgres.setup'
        Add-ValidationStep 'matrix.cdc' { Invoke-MatrixPostgresTests 'scenarios::cdc::' } -Requires cargo -DependsOn 'matrix.postgres.setup'
        if ($Postgres) {
            Add-ValidationStep 'matrix.report-queries' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-store','--lib','reports::','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.query-document-publication' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','query_document','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.operator-journal' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','operator_writes_are_journaled_as_the_operator','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.refusal-journal' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','refusal_journal','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.management-reads' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','management::tests::','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.class-connections' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','class_connections_use_their_own_postgres_principals','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.class-state' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','class_state_backfills_once_and_keeps_checkpoints_separate','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.class-execution' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','two_classes_use_their_own_rows_and_evidence','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.class-selection' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','classes_tied_at_the_highest_level_are_refused_before_the_source_is_reached','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.document-sync' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-workers','--test','document_sync','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.confluence-oauth' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    # The commit-failure case installs a deferred trigger on the test table.
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','document_sources::confluence_oauth::','--','--ignored','--test-threads=1')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
            Add-ValidationStep 'matrix.query-reverification' {
                Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_DATABASE_URL=$script:Validation.DatabaseUrl} {
                    Invoke-MatrixTests @('test','-p','munarium-matrix-server','--lib','changed_fingerprint_reverifies_and_failed_result_blocks_execution','--','--ignored')
                }
            } -Requires cargo -DependsOn 'matrix.postgres.setup'
        }
    }
    if ($BlackBox) {
        Add-ValidationStep 'matrix.blackbox.environment' {
            Assert-MatrixEnvironment @('MUNARIUM_MATRIX_TEST_DATABASE_URL','MUNARIUM_MATRIX_TEST_URL','MUNARIUM_MATRIX_TEST_TOKEN','MUNARIUM_MATRIX_TEST_MGMT_TOKEN','MUNARIUM_MATRIX_TEST_GRPC','MUNARIUM_MATRIX_TEST_SQLSERVER')
        } -DependsOn 'matrix.postgres.setup'
        Add-ValidationStep 'matrix.blackbox' {
            Invoke-ValidationEnvironment @{MUNARIUM_MATRIX_TEST_HTTP='1'} {
                Invoke-MatrixTests @('test','-p','munarium-matrix-conformance','--','--include-ignored','--skip','scenarios::mysql::','--skip','measure::','--nocapture')
            }
        } -Requires cargo -DependsOn 'matrix.blackbox.environment'
    }
    if ($MySql) {
        Add-ValidationStep 'matrix.mysql' {
            Assert-MatrixEnvironment @('MUNARIUM_MATRIX_TEST_MYSQL')
            Invoke-MatrixTests @('test','-p','munarium-matrix-conformance','scenarios::mysql::','--','--ignored','--nocapture')
        } -Requires cargo
    }
}
