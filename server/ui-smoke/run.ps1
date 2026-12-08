# SPDX-License-Identifier: Apache-2.0
param([switch]$Interim)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$project = 's19-' + [guid]::NewGuid().ToString('N').Substring(0, 10)
$source = Join-Path ([IO.Path]::GetTempPath()) $project
$capture = Join-Path $PSScriptRoot '../docs/design/server-ui-1.6/screenshots'
$compose = @('--project-name', $project, '-f', (Join-Path $PSScriptRoot 'compose.yaml'))

function New-TestSecret {
    [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(24)).ToLowerInvariant()
}

$testEnvironment = @{
    SMOKE_DB_PASSWORD = New-TestSecret
    SMOKE_RW = New-TestSecret
    SMOKE_MGMT = New-TestSecret
    SMOKE_SIGNING = New-TestSecret
    SMOKE_MATRIX_RO = New-TestSecret
    SMOKE_MATRIX_RW = New-TestSecret
    SMOKE_OIDC_SECRET = New-TestSecret
    SMOKE_COOKIE = [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(32)).Replace('+', '-').Replace('/', '_')
    SMOKE_INTERIM = if ($Interim.IsPresent) { '1' } else { '0' }
}
$previous = @{}
foreach ($name in $testEnvironment.Keys) {
    $previous[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    [Environment]::SetEnvironmentVariable($name, $testEnvironment[$name], 'Process')
}

function Invoke-Capture($files) {
    $bootstrap = $files + @('-f', (Join-Path $PSScriptRoot 'bootstrap.yaml'))
    try {
        docker compose @bootstrap up --no-build -d server
        # The PostgreSQL-backed Server starts in legacy fleet mode. Use the
        # ordinary cutover command and wait for the serving replica to register.
        $fleetEnabled = $false
        for ($attempt = 0; $attempt -lt 60; $attempt++) {
            $PSNativeCommandUseErrorActionPreference = $false
            docker compose @bootstrap exec -T server /munarium-server console-fleet enable --expected-replicas 1 --actor harbour-fixture > $null 2>&1
            $fleetEnabled = $LASTEXITCODE -eq 0
            $PSNativeCommandUseErrorActionPreference = $true
            if ($fleetEnabled) { break }
            Start-Sleep -Seconds 2
        }
        if (!$fleetEnabled) { throw 'The disposable Server fleet could not enable console sessions.' }
        docker compose @files up --no-build -d proxy lens
        docker compose @files run --no-deps --rm -e NODE_EXTRA_CA_CERTS=/tls/ca.crt browser node --input-type=module --eval 'import { ready, server } from "./fixtures.mjs"; await ready(server, "/version");'
        docker compose @files up --no-build -d matrix
        if (!$Interim) {
            docker compose @files run --no-deps --rm -e NODE_EXTRA_CA_CERTS=/tls/ca.crt browser node --input-type=module --eval 'import { ready, matrix } from "./fixtures.mjs"; await ready(matrix, "/version");'
            docker compose @files exec -T postgres psql -U smoke -d matrix -v ON_ERROR_STOP=1 -f /fixtures/document-status.sql
        }
        docker compose @files run --no-deps --rm browser
    }
    finally {
        docker compose @files down --volumes
    }
}

try {
    New-Item -ItemType Directory -Path $source, $capture -Force | Out-Null
    $repository = Join-Path $PSScriptRoot '../..'
    $revision = git -C $repository rev-parse HEAD
    $archive = Join-Path $source 'server.tar'
    $context = Join-Path $source 'server'
    New-Item -ItemType Directory -Path $context | Out-Null
    git -C $repository archive --format=tar "--output=$archive" "${revision}:server" -- . ':!ui-smoke'
    tar -xf $archive -C $context
    docker build --tag "$project-server" --build-arg "SOURCE_REVISION=$revision" $context
    docker compose @compose build matrix lens browser
    $variantErrors = @()
    try { Invoke-Capture $compose }
    catch { $variantErrors += "TLS variant: $($_.Exception.Message)" }
    try { Invoke-Capture ($compose + @('-f', (Join-Path $PSScriptRoot 'plaintext.yaml'))) }
    catch { $variantErrors += "Plaintext variant: $($_.Exception.Message)" }
    if ($variantErrors.Count) { throw ($variantErrors -join [Environment]::NewLine) }
}
finally {
    try {
        foreach ($service in 'browser', 'lens', 'matrix', 'server') {
            $image = "$project-$service"
            $exists = docker image ls --filter "reference=${image}:latest" --quiet
            if ($exists) { docker image rm $image }
        }
    }
    finally {
        $resolved = Resolve-Path -LiteralPath $source -ErrorAction SilentlyContinue
        if ($resolved -and $resolved.ProviderPath -eq [IO.Path]::GetFullPath($source)) {
            Remove-Item -LiteralPath $resolved.ProviderPath -Recurse -Force
        }
        foreach ($name in $previous.Keys) {
            [Environment]::SetEnvironmentVariable($name, $previous[$name], 'Process')
        }
    }
}
