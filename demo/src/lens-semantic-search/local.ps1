# SPDX-License-Identifier: Apache-2.0
[CmdletBinding()]
param(
    [ValidateSet('up','test','down','clean')][string]$Action = 'test',
    [ValidatePattern('^(?:d01-)?demo-[bd]-[a-z0-9-]+$')][string]$Project = 'demo-b-lens',
    [ValidateSet('all','python','dotnet','rust')][string]$Language = 'all'
)
$ErrorActionPreference = 'Stop'
if ((& docker context inspect --format '{{.Endpoints.docker.Host}}') -notmatch '^(npipe|unix)://' -or $LASTEXITCODE -ne 0) {
    throw 'Select a local Docker context'
}
if ((& docker info --format '{{.OSType}}') -ne 'linux' -or $LASTEXITCODE -ne 0) {
    throw 'Use Linux containers'
}
Push-Location $PSScriptRoot
$compose = @('compose', '--parallel', '1', '--env-file', '../../.env.local.sample', '-p', $Project, '-f', 'compose.yaml')
try {
    & docker @compose config --quiet
    if ($LASTEXITCODE -ne 0) { throw 'Invalid Compose configuration' }
    $languages = @('python', 'dotnet', 'rust')
    if ($Action -eq 'down' -or $Action -eq 'clean') {
        if ($Action -eq 'clean') {
            & docker @compose down --volumes
        }
        else {
            & docker @compose down
        }
        if ($LASTEXITCODE -ne 0) { throw 'Compose shutdown failed' }
        if ($Action -eq 'clean') {
            foreach ($runner in $languages) {
                $image = "$Project-$runner"
                $present = & docker image ls --quiet --filter "reference=${image}:latest"
                if ($LASTEXITCODE -ne 0) { throw "Could not check runner image $image" }
                if ($present) {
                    & docker image rm --no-prune $image
                    if ($LASTEXITCODE -ne 0) { throw "Could not remove runner image $image" }
                }
            }
        }
        return
    }

    if ($env:DEMO_PROFILE -and $env:DEMO_PROFILE -ne 'default') { throw 'Use the default fixture profile' }
    & ../../tools/demo_preflight.ps1 -Demo lens-semantic-search -FixtureProfile default
    if ($Action -eq 'up') {
        & docker @compose up -d server
        if ($LASTEXITCODE -ne 0) { throw 'Compose startup failed' }
        return
    }
    if ($Language -ne 'all') { $languages = @($Language.ToLowerInvariant()) }

    $run = [guid]::NewGuid().ToString('N')
    $report = "../../artifacts/lens-semantic-search/test/$run"
    New-Item -ItemType Directory -Force $report | Out-Null
    Write-Output "Reports: artifacts/lens-semantic-search/test/$run"
    & git rev-parse HEAD | Set-Content "$report/demo-revision.txt"
    try {
        & docker @compose up -d tls-bridge
        if ($LASTEXITCODE -ne 0) { throw "TLS setup failed" }
        & docker @compose build @languages
        if ($LASTEXITCODE -ne 0) { throw 'Runner build failed' }
        $gates = @{
            python = 'ruff check . && ruff format --check . && mypy --strict . && pytest -q'
            dotnet = 'trap "dotnet build-server shutdown" EXIT; dotnet format tests/LensDemo.Tests.csproj --verify-no-changes --no-restore && dotnet test tests/LensDemo.Tests.csproj -c Release --no-build --no-restore -nodeReuse:false -p:UseSharedCompilation=false'
            rust = 'cargo fmt --check && cargo clippy --offline --locked --all-targets -- -D warnings && cargo test --offline --locked'
        }
        foreach ($runner in $languages) {
            & docker @compose run --rm --no-deps -T --entrypoint sh $runner -ec $gates[$runner]
            if ($LASTEXITCODE -ne 0) { throw "$runner checks failed" }
        }
        & docker @compose up -d server
        if ($LASTEXITCODE -ne 0) { throw 'Compose startup failed' }
        foreach ($runner in $languages) {
            Write-Output $runner
            & docker @compose run --rm --no-deps -T $runner > "$report/$runner.json" 2> "$report/$runner.log"
            $exitCode = $LASTEXITCODE
            $runLog = Get-Content "$report/$runner.log"
            $runLog | Write-Output
            if ($exitCode -ne 0) { throw "$runner workflow failed" }
            $collectionLines = @($runLog | Select-String -CaseSensitive '^Collection (support-[a-f0-9]{12})$')
            if ($collectionLines.Count -ne 1) { throw "Expected one collection name for $runner" }
            $collection = $collectionLines[0].Matches[0].Groups[1].Value
            $compared = $false
            for ($attempt = 0; $attempt -lt 10; $attempt++) {
                $shadow = & docker @compose exec -T postgres psql -X -At -U lens_demo -d lens_demo -v ON_ERROR_STOP=1 -v "collection=$collection" -f /shadow.sql
                if ($LASTEXITCODE -ne 0) { throw 'Could not read shadow comparisons' }
                $shadow | Set-Content "$report/$runner-shadow.tsv"
                if (@($shadow -match '^semantic_index\|compared\|').Count -eq 2 -and @($shadow -match '^rerank\|compared\|').Count -eq 2) {
                    $compared = $true
                    break
                }
                Start-Sleep -Seconds 1
            }
            if (-not $compared) { throw "Missing successful shadow comparisons for $runner" }
            Get-Content -Raw "$report/$runner.json" | & docker @compose run --rm --no-deps -T "score-$runner" > "$report/$runner-table.txt"
            if ($LASTEXITCODE -ne 0) { throw "$runner scoring failed" }
            Get-Content "$report/$runner-table.txt"
        }
        if ($Language -eq 'all') {
            $expected = Get-Content -Raw "$report/python-table.txt"
            foreach ($runner in @('dotnet', 'rust')) {
                if ((Get-Content -Raw "$report/$runner-table.txt") -cne $expected) { throw "$runner ranking table differs" }
            }
        }
    }
    finally {
        & docker @compose logs --no-color server lens postgres > "$report/stack.log" 2>&1
        & docker @compose down
        if ($LASTEXITCODE -ne 0) { throw 'Compose shutdown failed' }
    }
}
finally {
    Pop-Location
}
