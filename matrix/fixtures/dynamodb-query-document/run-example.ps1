# SPDX-License-Identifier: Apache-2.0
# Local-only example: all Docker resources have unique names and are removed.
param([Parameter(Mandatory = $true)][string]$ServerImage)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$name = 'matrix-dynamo-doc-' + [guid]::NewGuid().ToString('N').Substring(0, 12)
$dbName = "$name-db"
$serverName = "$name-server"
$dynamoName = "$name-dynamo"
$networkCreated = $false
$dbCreated = $false
$serverCreated = $false
$dynamoCreated = $false
$matrixProcess = $null

function Check-Native([string]$operation) {
    if ($LASTEXITCODE -ne 0) { throw "$operation failed (exit $LASTEXITCODE)" }
}
function Wait-Http([string]$url) {
    foreach ($attempt in 1..90) {
        try { return Invoke-RestMethod -Uri $url -TimeoutSec 2 } catch { Start-Sleep -Seconds 1 }
    }
    throw "Service did not become ready at $url"
}
function Free-Port {
    $socket = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $socket.Start()
    try { return $socket.LocalEndpoint.Port } finally { $socket.Stop() }
}
function Wait-Slice([string]$document, [string]$date) {
    foreach ($attempt in 1..90) {
        $status = Invoke-RestMethod -Uri "$matrixUrl/v1/query-documents/$document/slices" -Headers $matrixHeaders
        $slice = $status.slices | Where-Object { $_.slice -eq $date } | Select-Object -First 1
        if ($slice -and $slice.state -eq 'failed') {
            throw "Slice $document refused: $($slice.refusal.code)"
        }
        if ($slice -and $slice.published) {
            return $slice
        }
        Start-Sleep -Seconds 1
    }
    throw "Slice $document did not finish"
}

Push-Location $root
try {
    $today = [DateTime]::UtcNow.Date
    if ($today -lt [datetime]'2026-01-15') { throw 'The fictional entries are not effective yet.' }
    $date = $today.ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture)
    $yesterday = $today.AddDays(-1).ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture)
    cargo build -p munarium-matrix-server --bin munarium-matrix
    Check-Native 'Matrix build'
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
    $matrixExe = Join-Path $target 'debug/munarium-matrix.exe'
    if (-not (Test-Path -LiteralPath $matrixExe)) { throw 'The example needs a Windows Matrix binary.' }

    docker network create $name | Out-Null
    Check-Native 'Network creation'
    $networkCreated = $true
    docker run --rm -d --name $dbName --network $name -e POSTGRES_USER=matrix -e POSTGRES_PASSWORD=matrix-dev -e POSTGRES_DB=matrix -p '127.0.0.1::5432' 'pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b' postgres -c wal_level=logical | Out-Null
    Check-Native 'PostgreSQL start'
    $dbCreated = $true
    foreach ($attempt in 1..90) {
        docker exec $dbName pg_isready -U matrix -d matrix 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) { break }
        Start-Sleep -Seconds 1
    }
    if ($LASTEXITCODE -ne 0) { throw 'PostgreSQL did not become ready' }
    $dbMapping = docker port $dbName 5432
    Check-Native 'PostgreSQL port lookup'
    $dbPort = [int](($dbMapping -split ':')[-1])
    $sqlFiles = @(git ls-files 'fixtures/t0/sql/*.sql')
    Check-Native 'Fixture SQL listing'
    if ($sqlFiles.Count -eq 0) { throw 'No tracked fixture SQL found' }
    foreach ($file in $sqlFiles) {
        if ($file -notmatch '^fixtures/t0/sql/[^/]+\.sql$') { throw 'Unexpected fixture SQL path' }
        Get-Content -Raw -LiteralPath $file | docker exec -i $dbName psql -U matrix -d matrix -v ON_ERROR_STOP=1 -q
        Check-Native 'Fixture SQL'
    }

    $architecture = docker info --format '{{.Architecture}}'
    Check-Native 'Docker architecture lookup'
    $dynamoImage = switch ($architecture) {
        { $_ -in @('x86_64', 'amd64') } { 'amazon/dynamodb-local@sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf'; break }
        { $_ -in @('aarch64', 'arm64') } { 'amazon/dynamodb-local@sha256:446231fef0b932e294c58f308f83ba8a582eb87837c3d4a45b25a7994c623c93'; break }
        default { throw "No pinned DynamoDB Local image for Docker architecture $architecture" }
    }
    docker run --rm -d --name $dynamoName -p '127.0.0.1::8000' $dynamoImage -jar DynamoDBLocal.jar -inMemory -sharedDb | Out-Null
    Check-Native 'DynamoDB Local start'
    $dynamoCreated = $true
    $dynamoMapping = docker port $dynamoName 8000
    Check-Native 'DynamoDB Local port lookup'
    $endpoint = "http://127.0.0.1:$([int](($dynamoMapping -split ':')[-1]))/"
    py -B fixtures/dynamodb-query-document/seed.py --endpoint $endpoint
    Check-Native 'DynamoDB fixture seed'

    docker run --rm -d --name $serverName --network $name -p '127.0.0.1::8080' -e MUNARIUM_HTTP_ADDR=0.0.0.0:8080 -e MUNARIUM_GRPC_ADDR=disabled -e MUNARIUM_OPS_ADDR=0.0.0.0:9090 -e MUNARIUM_STORE=postgres -e MUNARIUM_SOURCE_STORE=pg -e "MUNARIUM_DATABASE_URL=postgres://matrix:matrix-dev@${dbName}:5432/munarium" -e MUNARIUM_AUTH_MODE=static -e MUNARIUM_STATIC_TOKENS=fixture-rw:tenant-default:rw -e MUNARIUM_INFERENCE=enabled -e MUNARIUM_DATASTORE_BUILDER=enabled -e MUNARIUM_TOKEN_SECRET=fixture-dynamodb-secret-32-bytes -e MUNARIUM_REQUIRE_UID=true -e MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS=0 $ServerImage | Out-Null
    Check-Native 'Server start'
    $serverCreated = $true
    $serverMapping = docker port $serverName 8080
    Check-Native 'Server port lookup'
    $serverUrl = "http://127.0.0.1:$([int](($serverMapping -split ':')[-1]))"
    $serverVersion = Wait-Http "$serverUrl/version"
    if ($serverVersion.version -ne '1.5.2') { throw "Expected Server 1.5.2; got $($serverVersion.version)" }

    $httpPort = Free-Port
    do { $opsPort = Free-Port } while ($opsPort -eq $httpPort)
    $env:MUNARIUM_MATRIX_ROLE = 'all'
    $env:MUNARIUM_MATRIX_DYNAMODB_LOCAL = '1'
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
    $env:MUNARIUM_MATRIX_TARGET_SERVER_VERSION = '1.5.2'
    $matrixProcess = Start-Process -FilePath $matrixExe -WindowStyle Hidden -PassThru
    $matrixUrl = "http://127.0.0.1:$httpPort"
    $null = Wait-Http "$matrixUrl/healthz"
    $matrixHeaders = @{ Authorization = 'Bearer fixture-matrix' }
    $serverHeaders = @{ Authorization = 'Bearer fixture-rw'; 'X-Munarium-Uid' = 'fixture-operator' }
    $source = (Get-Content -Raw -LiteralPath 'fixtures/dynamodb-query-document/source.yaml').Replace('http://127.0.0.1:18085/', $endpoint)
    $contract = Get-Content -Raw -LiteralPath 'fixtures/assets/valid/contract.dynamodb-customer-balance.yaml'
    foreach ($asset in @($source, $contract)) {
        $null = Invoke-RestMethod -Method Post -Uri "$matrixUrl/v1/assets" -Headers $matrixHeaders -ContentType 'text/yaml' -Body $asset
    }
    $template = Get-Content -Raw -LiteralPath 'fixtures/dynamodb-query-document/document.yaml'
    foreach ($document in @('customer-balance-before', 'customer-balance-after', 'customer-balance-backfill')) {
        $sliceDate = if ($document -eq 'customer-balance-backfill') { $yesterday } else { $date }
        $asset = $template.Replace('customer-balance-before', $document).Replace('2000-01-01', $sliceDate)
        $null = Invoke-RestMethod -Method Post -Uri "$matrixUrl/v1/assets" -Headers $matrixHeaders -ContentType 'text/yaml' -Body $asset
    }
    foreach ($document in @('customer-balance-before', 'customer-balance-after', 'customer-balance-backfill')) {
        if ([DateTime]::UtcNow.Date -ne $today) { throw 'UTC date changed; rerun the fixture' }
        if ($document -eq 'customer-balance-after') {
            py -B fixtures/dynamodb-query-document/change.py --endpoint $endpoint
            Check-Native 'DynamoDB fixture change'
        }
        $backfill = $document -eq 'customer-balance-backfill'
        $sliceDate = if ($backfill) { $yesterday } else { $date }
        $body = @{ slice = $sliceDate } | ConvertTo-Json -Compress
        $response = Invoke-RestMethod -Method Post -Uri "$matrixUrl/v1/query-documents/$document/runs" -Headers $matrixHeaders -ContentType 'application/json' -Body $body -SkipHttpErrorCheck -StatusCodeVariable responseStatus
        if ($backfill) {
            if ($responseStatus -ne 400 -or $response.refusal.code -ne 'query_document_history_required') { throw 'Unexpected backfill response' }
            Write-Host 'Backfill refused: query_document_history_required'
        } else {
            if ($responseStatus -lt 200 -or $responseStatus -ge 300) { throw "Capture request failed ($responseStatus)" }
            $slice = Wait-Slice $document $sliceDate
            Write-Host "Published $($slice.path)"
        }
    }

    foreach ($asset in @(@('shapes', 'shape.yaml'), @('runbooks', 'runbook.yaml'))) {
        $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/$($asset[0])" -Headers $serverHeaders -ContentType 'text/yaml' -InFile "fixtures/dynamodb-query-document/$($asset[1])"
    }
    $run = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runbooks/dynamodb-query-fixture/runs" -Headers $serverHeaders
    $status = Invoke-RestMethod -Uri "$serverUrl/v1/runs/$($run.run_id)" -Headers $serverHeaders
    $resolve = $status.steps | Where-Object { $_.name -like 'resolveSources:*' }
    if ($resolve.detail.sources -ne 2) { throw 'Expected two published sources' }
    $approval = $status.steps | Where-Object { $_.state -eq 'awaiting_approval' } | Select-Object -First 1
    if (-not $approval) { throw 'Index cutover was not awaiting approval' }
    $null = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/runs/$($run.run_id)/steps/$($approval.ordinal)/approve" -Headers $serverHeaders
    $status = Invoke-RestMethod -Uri "$serverUrl/v1/runs/$($run.run_id)" -Headers $serverHeaders
    if ($status.state -ne 'done') { throw 'Index run did not complete' }
    $query = @{ query = 'customer balance'; top_k = 20; filter = @{ collections = @('dynamodb-query-fixture') } } | ConvertTo-Json -Depth 5
    $result = Invoke-RestMethod -Method Post -Uri "$serverUrl/v1/search" -Headers $serverHeaders -ContentType 'application/json' -Body $query
    $hashes = @()
    foreach ($document in @('customer-balance-before', 'customer-balance-after')) {
        $path = "reports/dynamodb-balances/$document/$date.md"
        $hits = @($result.hits | Where-Object { $_.source_path -eq $path })
        if ($hits.Count -eq 0) { throw "Search did not return $path" }
        $text = ($hits | ForEach-Object { $_.text }) -join "`n"
        $amount = if ($document -eq 'customer-balance-before') { '200' } else { '250' }
        $total = if ($document -eq 'customer-balance-before') { '300' } else { '350' }
        if (-not $text.Contains("| customer-1 | 2 | $amount |")) { throw "Unexpected cells in $path" }
        if (-not $text.Contains("| total_balance | sum | $total |")) { throw "Unexpected derivation in $path" }
        $hash = [regex]::Match($text, 'Logical result hash: (sha256:[a-f0-9]{64})')
        $evidence = [regex]::Match($text, 'Evidence: (ev-[a-z0-9]+)')
        if (-not $hash.Success -or -not $evidence.Success) { throw "Missing provenance in $path" }
        $rows = Invoke-RestMethod -Uri "$serverUrl/v1/evidence/$($evidence.Groups[1].Value)/rows" -Headers $serverHeaders
        if (@($rows.rows).Count -ne 2) { throw "Unexpected evidence row count for $path" }
        $hashes += $hash.Groups[1].Value
        Write-Host "Indexed $path with two evidence rows"
    }
    if ($hashes[0] -eq $hashes[1]) { throw 'Expected different logical result hashes' }
    Write-Host 'Capture hashes differ after the source change.'
} finally {
    if ($matrixProcess -and -not $matrixProcess.HasExited) { Stop-Process -Id $matrixProcess.Id }
    if ($serverCreated) { docker stop $serverName | Out-Null }
    if ($dynamoCreated) { docker stop $dynamoName | Out-Null }
    if ($dbCreated) { docker stop $dbName | Out-Null }
    if ($networkCreated) { docker network rm $name | Out-Null }
    Pop-Location
}
