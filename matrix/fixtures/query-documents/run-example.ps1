# SPDX-License-Identifier: Apache-2.0
# Run from a fresh disposable stack; no existing Docker resources are modified.
param(
    [Parameter(Mandatory = $true)][string]$ServerImage,
    [string]$LensImage = "",
    [switch]$ClientExamples
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$fixtureName = 'matrix-querydoc-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$dbName = "$fixtureName-db"
$serverName = "$fixtureName-server"
$lensName = "$fixtureName-lens"
$networkCreated = $false
$dbCreated = $false
$serverCreated = $false
$lensCreated = $false
$matrixProcess = $null

function Check-Native([string]$operation) {
    if ($LASTEXITCODE -ne 0) { throw "$operation failed (exit $LASTEXITCODE)" }
}
function Wait-Http([string]$url) {
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        try { return Invoke-RestMethod -Uri $url -TimeoutSec 2 } catch { Start-Sleep -Seconds 1 }
    }
    throw "Service did not become ready at $url"
}
function Free-Port {
    $socket = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $socket.Start()
    try { return $socket.LocalEndpoint.Port } finally { $socket.Stop() }
}
function Sql-File([string]$path) {
    Get-Content -Raw -LiteralPath $path | docker exec -i $dbName psql -U matrix -d matrix -v ON_ERROR_STOP=1 -q
    Check-Native 'Fixture SQL'
}
function Await-Slice([string]$date, [string]$name = 'fictional-pipeline') {
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        $result = Invoke-RestMethod -Uri "$matrixUrl/v1/query-documents/$name/slices" -Headers $matrixHeaders
        $slice = $result.slices | Where-Object { $_.slice -eq $date }
        if ($slice.state -eq 'failed') { throw "Slice $date refused: $($slice.refusal.code)" }
        if ($slice.published -and $slice.state -eq 'done') { return $slice }
        Start-Sleep -Seconds 1
    }
    throw "Slice $date did not publish"
}

Push-Location $root
try {
    if ([DateTime]::UtcNow.Date -lt [datetime]'2026-10-31') { throw 'The fixture slice dates must not be in the future.' }
    Write-Host 'Building Matrix from this checkout'
    cargo build -p munarium-matrix-server --bin munarium-matrix
    Check-Native 'Matrix build'
    $matrixExe = Join-Path $root 'target/debug/munarium-matrix.exe'
    if (-not (Test-Path -LiteralPath $matrixExe)) { throw 'This example needs a Windows Rust build.' }

    docker network create $fixtureName | Out-Null
    Check-Native 'Docker network creation'
    $networkCreated = $true
    docker run -d --name $dbName --network $fixtureName -e POSTGRES_USER=matrix -e POSTGRES_PASSWORD=matrix-dev -e POSTGRES_DB=matrix -p '127.0.0.1::5432' 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b' postgres -c wal_level=logical | Out-Null
    Check-Native 'PostgreSQL start'
    $dbCreated = $true
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        docker exec $dbName pg_isready -U matrix -d matrix 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) { break }
        Start-Sleep -Seconds 1
    }
    if ($LASTEXITCODE -ne 0) { throw 'PostgreSQL did not become ready' }
    $dbMapping = docker port $dbName 5432
    Check-Native 'PostgreSQL port lookup'
    $dbPort = [int](($dbMapping -split ':')[-1])
    foreach ($file in (Get-ChildItem -LiteralPath 'fixtures/t0/sql' -Filter '*.sql' | Sort-Object Name)) { Sql-File $file.FullName }

    if ($LensImage) {
        docker run -d --name $lensName --network $fixtureName --network-alias lens -p '127.0.0.1::8787' -e LENS_HOST=0.0.0.0 -e LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1 $LensImage | Out-Null
        Check-Native 'Lens start'
        $lensCreated = $true
        $lensMapping = docker port $lensName 8787
        Check-Native 'Lens port lookup'
        $lensPort = [int](($lensMapping -split ':')[-1])
        Write-Host 'Waiting for Lens models to become ready'
        $null = Wait-Http "http://127.0.0.1:$lensPort/readyz"
    }
    docker run -d --name $serverName --network $fixtureName -p '127.0.0.1::8080' -e MUNARIUM_HTTP_ADDR=0.0.0.0:8080 -e MUNARIUM_GRPC_ADDR=disabled -e MUNARIUM_OPS_ADDR=0.0.0.0:9090 -e MUNARIUM_STORE=postgres -e MUNARIUM_SOURCE_STORE=pg -e "MUNARIUM_DATABASE_URL=postgres://matrix:matrix-dev@${dbName}:5432/munarium" -e MUNARIUM_AUTH_MODE=static -e MUNARIUM_STATIC_TOKENS=fixture-rw:tenant-default:rw,fixture-mgmt:tenant-default:mgmt -e MUNARIUM_INFERENCE=enabled -e MUNARIUM_DATASTORE_BUILDER=enabled -e MUNARIUM_TOKEN_SECRET=fixture-query-document-secret-32-bytes -e MUNARIUM_REQUIRE_UID=true -e MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS=0 $ServerImage | Out-Null
    Check-Native 'Server start'
    $serverCreated = $true
    $serverMapping = docker port $serverName 8080
    Check-Native 'Server port lookup'
    $serverPort = [int](($serverMapping -split ':')[-1])
    $serverUrl = "http://127.0.0.1:$serverPort"
    $serverVersion = Wait-Http "$serverUrl/version"
    if ($serverVersion.version -ne '1.5.2') { throw "Expected Server 1.5.2; got $($serverVersion.version)" }

    $httpPort = Free-Port
    do { $opsPort = Free-Port } while ($opsPort -eq $httpPort)
    $env:MUNARIUM_MATRIX_ROLE = 'all'
    $env:MUNARIUM_MATRIX_HTTP_ADDR = "127.0.0.1:$httpPort"
    $env:MUNARIUM_MATRIX_OPS_ADDR = "127.0.0.1:$opsPort"
    $env:MUNARIUM_MATRIX_GRPC_ADDR = 'disabled'
    # Plain HTTP on loopback against a plain-HTTP Server, by explicit setting.
    $env:MUNARIUM_MATRIX_TLS = 'disabled'
    $env:MUNARIUM_MATRIX_OUTBOUND_TLS = 'optional'
    $env:MUNARIUM_MATRIX_DATABASE_URL = "postgres://matrix_owner:matrix-owner-dev@127.0.0.1:$dbPort/matrix"
    $env:MUNARIUM_MATRIX_AUTH_MODE = 'static'
    $env:MUNARIUM_MATRIX_STATIC_TOKENS = 'fixture-matrix:tenant-default:rw'
    $env:MUNARIUM_MATRIX_SERVER_URL = $serverUrl
    $env:MUNARIUM_MATRIX_SERVER_TOKEN_REF = 'env:MATRIX_FIXTURE_SERVER_TOKEN'
    $env:MATRIX_FIXTURE_SERVER_TOKEN = 'fixture-rw'
    $env:MATRIX_QUERY_DOCUMENT_TEST_READER = "postgres://matrix_reader:matrix-reader-dev@127.0.0.1:$dbPort/matrix"
    $env:MUNARIUM_MATRIX_TARGET_SERVER_VERSION = '1.5.2'
    $matrixProcess = Start-Process -FilePath $matrixExe -WindowStyle Hidden -PassThru
    $matrixUrl = "http://127.0.0.1:$httpPort"
    $null = Wait-Http "$matrixUrl/healthz"
    $matrixHeaders = @{ Authorization = 'Bearer fixture-matrix' }
    $serverHeaders = @{ Authorization = 'Bearer fixture-rw'; 'X-Munarium-Uid' = 'fixture-operator' }
    $managementHeaders = @{ Authorization = 'Bearer fixture-mgmt'; 'X-Munarium-Uid' = 'fixture-operator' }
    foreach ($asset in @('source.yaml', 'joined-contract.yaml', 'events-contract.yaml', 'document.yaml')) {
        $null = Invoke-RestMethod -Method Post -Uri "$matrixUrl/v1/assets" -Headers $matrixHeaders -ContentType 'text/yaml' -InFile "fixtures/query-documents/$asset"
    }
    foreach ($capture in @(@('2026-09-30', 'first-slice.sql'), @('2026-10-31', 'second-slice.sql'))) {
        Sql-File "fixtures/query-documents/$($capture[1])"
        $body = @{ slice = $capture[0] } | ConvertTo-Json -Compress
        $null = Invoke-RestMethod -Method Post -Uri "$matrixUrl/v1/query-documents/fictional-pipeline/runs" -Headers $matrixHeaders -ContentType 'application/json' -Body $body
        $slice = Await-Slice $capture[0]
        Write-Host "Published $($slice.path)"
    }

    foreach ($asset in @(@('shapes', 'shape.yaml'), @('runbooks', 'runbook.yaml'))) {
        $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/$($asset[0])" -Headers $serverHeaders -ContentType 'text/yaml' -InFile "fixtures/query-documents/$($asset[1])"
    }
    $run = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runbooks/query-document-fixture/runs" -Headers $serverHeaders
    $status = Invoke-RestMethod -Uri "$serverUrl/v1/runs/$($run.run_id)" -Headers $serverHeaders
    $resolve = $status.steps | Where-Object { $_.name -like 'resolveSources:*' }
    if ($resolve.detail.sources -ne 2) { throw 'Expected two bound sources' }
    $step = $status.steps | Where-Object { $_.state -eq 'awaiting_approval' } | Select-Object -First 1
    if (-not $step) { throw 'Index cutover was not awaiting approval' }
    $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runs/$($run.run_id)/steps/$($step.ordinal)/approve" -Headers $serverHeaders
    $status = Invoke-RestMethod -Uri "$serverUrl/v1/runs/$($run.run_id)" -Headers $serverHeaders
    if ($status.state -ne 'done') { throw 'Index run did not complete' }
    if ($LensImage) {
        Write-Host 'Probing Lens and building a semantic index'
        $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/providers" -Headers $serverHeaders -ContentType 'text/yaml' -InFile 'fixtures/query-documents/lens-provider.yaml'
        $probe = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/providers/query-document-lens/inference-probe" -Headers $managementHeaders -TimeoutSec 180
        if (-not $probe.passed) { throw 'Lens inference probe did not pass' }
        $binding = @{ expected_revision = 0; provider_config = 'query-document-lens'; embedding = @{ model = 'gte-modernbert-base-int8' }; rerank = @{ model = 'gte-reranker-modernbert-base-int8'; max_candidates = 20 }; shadow = @{ semantic_index = $false; rerank = $false }; timeout_ms = 30000 } | ConvertTo-Json -Depth 6
        $bound = Invoke-RestMethod -Method Put -Uri "$serverUrl/v1/collections/query-document-fixture/inference" -Headers $managementHeaders -ContentType 'application/json' -Body $binding
        $body = @{ kind = 'semantic'; collection_id = $bound.collection_id } | ConvertTo-Json -Compress
        $job = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/index-build-jobs" -Headers $serverHeaders -ContentType 'application/json' -Body $body
        for ($attempt = 0; $attempt -lt 180; $attempt++) {
            $jobStatus = Invoke-RestMethod -Uri "$serverUrl/v1/index-build-jobs/$($job.job_id)" -Headers $serverHeaders
            if ($jobStatus.state -eq 'succeeded') { break }
            if ($jobStatus.state -in @('failed', 'cancelled', 'superseded')) { throw "Semantic build ended: $($jobStatus.state)" }
            Start-Sleep -Seconds 1
        }
        if ($jobStatus.state -ne 'succeeded') { throw 'Semantic build did not complete' }
        $state = Invoke-RestMethod -Uri "$serverUrl/v1/collections/query-document-fixture/inference" -Headers $managementHeaders
        $body = @{ expected_revision = $state.revision } | ConvertTo-Json -Compress
        $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/collections/query-document-fixture/inference/enroll" -Headers $managementHeaders -ContentType 'application/json' -Body $body
    }
    $query = @{ query = 'fictional event amounts'; top_k = 20; filter = @{ collections = @('query-document-fixture') } } | ConvertTo-Json -Depth 5
    $result = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/search" -Headers $serverHeaders -ContentType 'application/json' -Body $query
    if ($LensImage) {
        $embedding = $result.execution.stages | Where-Object { $_.stage -eq 'embedding' -and $_.applied }
        $rerank = $result.execution.stages | Where-Object { $_.stage -eq 'reranking' -and $_.applied }
        if (-not $embedding -or -not $rerank) { throw 'Search did not apply both Lens stages' }
        Write-Host 'Lens embedding and reranking were applied'
    }
    $allEvidence = @()
    foreach ($expected in @(@('2026-09-30', 1), @('2026-10-31', 2))) {
        $hits = @($result.hits | Where-Object { $_.source_path -eq "reports/fictional-pipeline/fictional-pipeline/$($expected[0]).md" })
        if ($hits.Count -eq 0) { throw "Search did not return $($expected[0])" }
        $text = ($hits | ForEach-Object { $_.text }) -join "`n"
        if (-not $text.Contains('| 1 | west | 10 |') -or $text.Contains('hidden-fixture')) {
            throw "Unexpected result content for $($expected[0])"
        }
        $hasSecondEvent = $text.Contains('| 2 | west | 20 |')
        if ($hasSecondEvent -ne ($expected[1] -eq 2)) { throw "Unexpected event coverage for $($expected[0])" }
        $ids = @($hits | ForEach-Object { [regex]::Matches($_.text, 'Evidence: (ev-[a-z0-9]+)') } | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
        if ($ids.Count -ne 2) { throw "Expected two evidence IDs for $($expected[0])" }
        $allEvidence += $ids
        foreach ($id in $ids) {
            $rows = Invoke-RestMethod -Uri "$serverUrl/v1/evidence/$id/rows" -Headers $serverHeaders
            if (@($rows.rows).Count -ne $expected[1]) { throw "Unexpected evidence row count for $id" }
        }
        Write-Host "Indexed $($expected[0]); two evidence records each have $($expected[1]) row(s)"
    }
    if (@($allEvidence | Sort-Object -Unique).Count -ne 4) { throw 'Evidence IDs must be distinct across sections and slices' }
    if ($ClientExamples) {
        Write-Host 'Running client examples against the fixture'
        $env:MUNARIUM_MATRIX_URL = $matrixUrl
        $env:MUNARIUM_MATRIX_TOKEN = 'fixture-matrix'
        $env:MUNARIUM_MATRIX_TEST_URL = $matrixUrl
        $env:MUNARIUM_MATRIX_TEST_TOKEN = 'fixture-matrix'
        $env:MUNARIUM_MATRIX_QUERY_DOCUMENT_FIXTURE = '1'
        $env:PYTHONPATH = Join-Path $root 'clients/python/src'
        python clients/python/examples/query_document.py
        Check-Native 'Python client example'
        $null = Await-Slice '2026-09-30' 'fictional-pipeline-python'
        python -m pytest clients/python/tests -q -rs
        Check-Native 'Python client tests'
        cargo run -p munarium-matrix-client --example query_document
        Check-Native 'Rust client example'
        $null = Await-Slice '2026-09-30' 'fictional-pipeline-rust'
        Push-Location 'clients/dotnet'
        try {
            $env:MSBUILDDISABLENODEREUSE = '1'
            $env:UseSharedCompilation = 'false'
            dotnet build -nodeReuse:false -p:UseSharedCompilation=false
            Check-Native '.NET client build'
            dotnet test tests/Ioka.Munarium.Matrix.Client.Tests --no-build -nodeReuse:false -p:UseSharedCompilation=false
            Check-Native '.NET client tests'
        } finally {
            dotnet build-server shutdown
            Pop-Location
        }
        $null = Await-Slice '2026-09-30' 'fictional-pipeline-dotnet'
        Push-Location 'clients/java'
        try {
            .\gradlew.bat test --no-daemon --max-workers=2 --rerun-tasks --console=plain
            Check-Native 'Java client tests'
        } finally { Pop-Location }
        $null = Await-Slice '2026-09-30' 'fictional-pipeline-java'
        Write-Host 'All four client examples published their requested slice'
    }
} finally {
    if ($matrixProcess -and -not $matrixProcess.HasExited) { Stop-Process -Id $matrixProcess.Id }
    if ($serverCreated) { docker rm -f $serverName | Out-Null }
    if ($lensCreated) { docker rm -f $lensName | Out-Null }
    if ($dbCreated) { docker rm -f $dbName | Out-Null }
    if ($networkCreated) { docker network rm $fixtureName | Out-Null }
    Pop-Location
}
