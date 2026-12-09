# SPDX-License-Identifier: Apache-2.0
param(
    [Parameter(Mandatory)]
    [ValidateSet('Rehearsal', 'Dry', 'Start', 'Upstream', 'Check', 'Stop')]
    [string]$Command
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$dry = $Command -in 'Dry', 'Rehearsal'
$project = if ($dry) { 'q01-fix2-rehearsal' } else { 'q01-live' }
$serverRoot = Split-Path $PSScriptRoot
$repo = Split-Path $serverRoot
$scratch = Join-Path $serverRoot 'scratch/q01'
$state = Join-Path $scratch $project
$settings = if ($dry) { Join-Path $state '.env' } else { Join-Path $scratch '.env' }
$stateFile = Join-Path $state 'fixtures.json'
$gate = Join-Path $env:USERPROFILE '.cargo/gate/gated.ps1'
$base = @('--project-name', $project, '-f', "$serverRoot/ui-smoke/compose.yaml", '-f', "$PSScriptRoot/compose.yaml")
if ($dry) {
    $base += @('-f', "$PSScriptRoot/dry.yaml", '--profile', 'dry')
    # Compose expands DNS settings even when starting only the resolver.
    $env:Q01_DNS_ADDRESS = '127.0.0.11'
}
$keys = 'Q01_TENANT_ID', 'Q01_CLIENT_ID', 'Q01_CLIENT_SECRET', 'Q01_MGMT_GROUP', 'Q01_VIEW_GROUP', 'Q01_COOKIE_SECRET', 'Q01_SIGN_OUT_URL'
$results = [Collections.Generic.List[string]]::new()

function Assert-Ignored([string]$Path) {
    git -C $repo check-ignore --quiet -- $Path
}

function New-Secret {
    [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(24)).ToLowerInvariant()
}

function Use-Settings {
    $fixtures = Get-Content -LiteralPath $stateFile -Raw | ConvertFrom-Json -AsHashtable
    $identity = @{}
    foreach ($line in Get-Content -LiteralPath $settings) {
        if ($line -match '^\s*(#.*)?$') { continue }
        if ($line -notmatch '^([A-Z_][A-Z_0-9]*)=(\S+)$' -or $Matches[1] -notin $keys) {
            throw 'Use the keys and unquoted KEY=value syntax in .env.example.'
        }
        if ($identity.ContainsKey($Matches[1])) { throw 'Duplicate key in the qualification env file.' }
        $identity[$Matches[1]] = $Matches[2]
    }
    foreach ($key in $keys) {
        if (!$identity[$key] -or $identity[$key] -match '[<>`$"''\\]') {
            throw "Fill in $key in the qualification env file."
        }
    }
    foreach ($key in 'Q01_TENANT_ID', 'Q01_CLIENT_ID', 'Q01_MGMT_GROUP', 'Q01_VIEW_GROUP') {
        if (!$dry -and $identity[$key] -notmatch '^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$') {
            throw "$key must be a UUID."
        }
        if (!$dry) { $identity[$key] = $identity[$key].ToLowerInvariant() }
    }
    if ($identity.Q01_MGMT_GROUP -eq $identity.Q01_VIEW_GROUP -or
        $identity.Q01_COOKIE_SECRET -notmatch '^[A-Za-z0-9_-]{43}=?$') {
        throw 'Use distinct groups and a base64url-encoded 32-byte cookie secret.'
    }
    foreach ($key in $keys) { [Environment]::SetEnvironmentVariable($key, $identity[$key], 'Process') }
    foreach ($key in $fixtures.Keys) { [Environment]::SetEnvironmentVariable($key, $fixtures[$key], 'Process') }
    $env:SMOKE_OIDC_SECRET = if ($dry) { $identity.Q01_CLIENT_SECRET } else { 'unused' }
    $env:SMOKE_COOKIE = $identity.Q01_COOKIE_SECRET
    $env:Q01_MODE = if ($dry) { 'dry' } else { 'live' }
    $env:Q01_SIGN_OUT_DOMAIN = if ($dry) { 'issuer.q01.test:8443' } else { 'login.microsoftonline.com' }
    $env:Q01_HOST_PORT = if ($dry) { '0' } else { '4180' }
    $env:Q01_ORIGIN = if ($dry) { 'https://proxy:4180' } else { 'https://q01-console.localhost:4180' }
    $env:Q01_ISSUER = if ($dry) { 'https://issuer.q01.test:8443' } else {
        "https://login.microsoftonline.com/$($identity.Q01_TENANT_ID)/v2.0"
    }
    # A JSON-quoted scalar is also valid YAML. The map stays in scratch.
    $management = ConvertTo-Json $identity.Q01_MGMT_GROUP -Compress
    $viewer = ConvertTo-Json $identity.Q01_VIEW_GROUP -Compress
    @"
version: 1
operators:
  - match: {group: $management}
    tenant: harbour
    server: mgmt
    matrix: [ro, rw, mgmt]
  - match: {group: $viewer}
    tenant: harbour
    server: view
    matrix: [ro, mgmt]
"@ | Set-Content -LiteralPath "$state/identity.yaml" -Encoding utf8
}

function Invoke-Compose {
    docker compose @base @passFiles @args
}

function Invoke-Browser([string]$Operation) {
    Invoke-Compose run --rm --no-deps browser bash /smoke/browser.sh /smoke/q01.mjs $Operation
}

function Get-PinnedMatrixRevision([string]$Revision) {
    $pin = git -C $repo show "${Revision}:server/src/munarium-core/src/matrix_pin.rs" | Out-String
    if ($pin -notmatch '(?m)^pub const PUBLISHER_REVISION: &str = "([0-9a-f]{40})";\r?$') {
        throw "No Matrix publisher revision found in Server commit $Revision."
    }
    $Matches[1]
}

function Build-Images {
    $revision = git -C $repo rev-parse HEAD
    $env:SMOKE_MATRIX_REV = Get-PinnedMatrixRevision $revision
    Write-Host "Building Q-01 against Matrix $env:SMOKE_MATRIX_REV"
    $context = Join-Path $state 'build'
    New-Item -ItemType Directory -Path "$context/server" | Out-Null
    try {
        git -C $repo archive "--output=$context/server.tar" "${revision}:server" -- . ':!ui-smoke' ':!q01'
        tar -xf "$context/server.tar" -C "$context/server"
        pwsh -NoProfile -File $gate docker build --tag "$project-server" --build-arg "SOURCE_REVISION=$revision" --build-arg BUILD_VERSION=1.6.0 "$context/server"
        pwsh -NoProfile -File $gate docker compose @base build matrix lens browser
    } finally {
        if ((Resolve-Path -LiteralPath $context).ProviderPath -eq [IO.Path]::GetFullPath($context)) {
            Remove-Item -LiteralPath $context -Recurse -Force
        }
    }
    Set-Content -LiteralPath "$state/revision" -Value $revision
}

function Start-Main {
    if ($dry) {
        Invoke-Compose up --no-build -d resolver
        $resolver = Invoke-Compose ps -q resolver
        $env:Q01_DNS_ADDRESS = docker inspect --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' $resolver
        if (!$env:Q01_DNS_ADDRESS) { throw 'The disposable DNS resolver has no IPv4 address.' }
    }
    $bootstrap = @('-f', "$serverRoot/ui-smoke/bootstrap.yaml")
    docker compose @base @bootstrap up --no-build -d server
    $enabled = $false
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
        $PSNativeCommandUseErrorActionPreference = $false
        docker compose @base @bootstrap exec -T server /munarium-server console-fleet enable --expected-replicas 1 --actor q01-fixture > $null 2>&1
        $enabled = $LASTEXITCODE -eq 0
        $PSNativeCommandUseErrorActionPreference = $true
        if ($enabled) { break }
        Start-Sleep -Seconds 2
    }
    if (!$enabled) { throw 'The disposable fleet could not enable console sessions.' }
    if ($dry) { Invoke-Compose up --no-build -d issuer }
    Invoke-Compose up --no-build -d proxy lens
    Invoke-Browser server-ready
    Invoke-Compose up --no-build -d matrix
    Invoke-Browser seed
    Set-Content -LiteralPath "$state/pass" -Value main
    # Copy only the public CA. No leaf key leaves Docker.
    Invoke-Compose exec -T postgres cat /tls/ca.crt | Set-Content -LiteralPath "$state/ca.crt" -Encoding ascii
}

function Start-Upstream {
    Invoke-Compose up --no-build -d proxy lens
    Invoke-Browser server-ready
    Invoke-Compose up --no-build -d matrix
    Invoke-Browser ready
    Set-Content -LiteralPath "$state/pass" -Value upstream
}

function Result([string]$Label, [bool]$Passed) {
    $line = if ($Passed) { "PASS $Label" } else { "FAIL $Label" }
    $results.Add($line)
    Write-Host $line
}

function Read-Database([string]$Database, [string]$Query) {
    Invoke-Compose exec -T postgres psql -X -U smoke -d $Database -At -v ON_ERROR_STOP=1 -c $Query 2>$null
}

function Check-RefreshedTokens {
    $reasons = Read-Database smoke @'
SELECT DISTINCT a.refusal_code
  FROM console_actions a
  JOIN console_proxy_session_watermarks w USING (tenant_id, issuer, subject)
 WHERE a.action = 'sign-in.refused' AND a.outcome = 'refused'
   AND a.refusal_code = CASE WHEN w.signed_out THEN 'signed_out' ELSE 'session_revoked' END
   AND a.at >= w.ended_at
   AND substring(a.display_name FROM '^Refreshed fixture operator ([0-9]+)$')::bigint
       > extract(epoch FROM w.ended_at)
'@
    Result 'F5 revoke: Server verified a refresh ID token issued after revocation' ('session_revoked' -in $reasons)
    Result 'F5 sign-out: Server verified a refresh ID token issued after sign-out' ('signed_out' -in $reasons)
}

function Compare-Journal {
    $ok = $false
    try {
        $actions = Read-Database smoke "SELECT id || '|' || issuer || '#' || subject FROM console_actions WHERE action='matrix.source.sync' AND outcome='ok' AND auth_kind='proxy' AND subject <> ''"
        $journal = Read-Database matrix "SELECT request_id || '|' || actor FROM matrix.journal WHERE kind='schedule_sync' AND outcome='ok' AND actor <> ''"
        $ok = @($actions | Where-Object { $_ -in $journal }).Count -gt 0
    } catch {
        $ok = $false
    }
    Result 'Matrix journal and Server action match on request ID and subject' $ok
}

function Check-Sync {
    $status = ''
    for ($attempt = 0; $attempt -lt 30; $attempt++) {
        $status = Read-Database matrix @'
SELECT concat_ws('|', j.state, COALESCE(r.state, ''), COALESCE(r.entity, ''), COALESCE(r.refusal_json->>'code', ''))
FROM matrix.sync_jobs j LEFT JOIN matrix.sync_runs r ON r.id = j.run_id
WHERE j.tenant_id = 'harbour' AND j.source_name = 'harbour-register'
ORDER BY j.created_at DESC, j.id DESC LIMIT 1
'@
        if ($status -match '^(done|refused|failed)\|') { break }
        Start-Sleep -Seconds 2
    }
    Result 'Harbour register CDC sync completed' ($status -eq 'done|ok|piers|')
    if ($status -match '^(?:refused|failed)\|[^|]*\|[^|]*\|([a-z0-9_]+)$') {
        Write-Host "CDC sync ended with $($Matches[1])"
    }
}

function Confirm-Observed([string]$Label) {
    Result $Label ((Read-Host "Observed $Label [y/N]") -eq 'y')
}

function Check-Pass {
    if ($env:Q01_PASS -eq 'main') {
        Result 'Server qualified Lens over HTTPS during startup' $true
        if ($dry) {
            $PSNativeCommandUseErrorActionPreference = $false
            Invoke-Compose run --rm --no-deps dns-check | Out-Null
            $dnsCode = $LASTEXITCODE
            $PSNativeCommandUseErrorActionPreference = $true
            Result 'System musl resolver reproduced IPv6-only failure with working IPv4' ($dnsCode -eq 0)
        }
    }
    $PSNativeCommandUseErrorActionPreference = $false
    $lines = @(Invoke-Browser check)
    $code = $LASTEXITCODE
    $PSNativeCommandUseErrorActionPreference = $true
    foreach ($line in $lines) {
        if ($line -match '^(PASS|FAIL) ') { $results.Add($line); Write-Host $line }
    }
    if ($code -ne 0 -and !($lines -match '^FAIL ')) { Result 'Browser checker ran to completion' $false }
    if ($env:Q01_PASS -eq 'main') {
        Compare-Journal
        Check-Sync
        if ($dry) { Check-RefreshedTokens }
    }
    if ($dry) { return }
    if ($env:Q01_PASS -eq 'main') {
        $proxySessions = @{}
        foreach ($row in Read-Database smoke "SELECT DISTINCT role || '|' || COALESCE(revoked_reason, '') FROM console_sessions WHERE auth_kind='proxy'") {
            $proxySessions[$row] = $true
        }
        Result 'Mapped management sign-in' ($null -ne ($proxySessions.Keys | Where-Object { $_ -like 'mgmt|*' }))
        Result 'Revocation recorded, both viewer reloads refused and deliberate sign-in restored access' ($proxySessions.ContainsKey('view|revoked') -and (Read-Host 'Observed Session revoked on both viewer reloads and successful deliberate sign-in [y/N]') -eq 'y')
        Result 'Sign-out recorded and Entra sign-in or account picker shown' ($proxySessions.ContainsKey('mgmt|sign-out') -and (Read-Host 'Observed Entra sign-in or account picker when reopening /admin after sign-out [y/N]') -eq 'y')
        Confirm-Observed 'mapped viewer can read and sees no actions'
        Confirm-Observed 'unmapped sign-in refused by Server'
        Confirm-Observed 'main plaintext banner absent'
        Confirm-Observed 'main transport item absent'
    } else {
        Confirm-Observed 'upstream sign-in'
        Confirm-Observed 'upstream banner on console pages'
        Confirm-Observed 'upstream transport item present'
    }
    Confirm-Observed 'console session cookie is Secure'
    Confirm-Observed 'console sends HSTS'
}

function Write-Receipt([string]$Name) {
    $file = Join-Path $scratch "$Name-receipt.md"
    $revision = Get-Content -LiteralPath "$state/revision"
    $matrixRevision = Get-PinnedMatrixRevision $revision
    $lensRevision = '5f6bca8d4dda0e29eac05e18777171854ea5aa07'
    $buildInfo = [Collections.Generic.List[string]]::new()
    $services = @('server', 'matrix', 'lens', 'proxy', 'postgres')
    if ($dry) { $services += @('issuer', 'resolver') }
    foreach ($service in $services) {
        $container = Invoke-Compose ps -q $service
        $digest = docker inspect --format '{{.Image}}' $container
        $buildInfo.Add("- ${service}: $digest")
    }
    $matrixVersion = docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.version"}}' "$project-matrix"
    if (!$matrixVersion -or $matrixVersion -eq '<no value>') { throw 'The Matrix image has no version label.' }
    $buildInfo.Add("- Browser: $(docker image inspect --format '{{.Id}}' "$project-browser")")
    @(
        '<!-- SPDX-License-Identifier: Apache-2.0 -->'
        "# Q-01 $Name receipt"
        ''
        "- Date (UTC): $([DateTime]::UtcNow.ToString('yyyy-MM-dd'))"
        "- Server 1.6.0 qualification source (package 1.6.0): $revision"
        "- Matrix $matrixVersion source: $matrixRevision"
        "- Lens 1.6.0 source: $lensRevision"
        '- oauth2-proxy: 7.12.0'
        ''
        '## Images'
        ''
        $buildInfo
        ''
        '## Steps and outcomes'
        ''
        $results | ForEach-Object { "- $_" }
    ) | Set-Content -LiteralPath $file -Encoding utf8
    Write-Host "Receipt saved under server/scratch/q01/$Name-receipt.md"
}

function Stop-Stack {
    # Teardown does not need the live identity file or actual credentials.
    $env:SMOKE_DB_PASSWORD = 'unused'
    if (!$env:Q01_HOST_PORT) { $env:Q01_HOST_PORT = '4180' }
    foreach ($key in $keys + @('Q01_ISSUER', 'Q01_ORIGIN', 'Q01_MODE', 'Q01_SIGN_OUT_DOMAIN', 'SMOKE_RW', 'SMOKE_MGMT',
        'SMOKE_SIGNING', 'SMOKE_MATRIX_RO', 'SMOKE_MATRIX_RW', 'SMOKE_OIDC_SECRET', 'SMOKE_COOKIE')) {
        if (![Environment]::GetEnvironmentVariable($key, 'Process')) {
            [Environment]::SetEnvironmentVariable($key, 'unused', 'Process')
        }
    }
    Invoke-Compose down --volumes
    foreach ($service in 'server', 'matrix', 'lens', 'browser') {
        $image = "$project-$service"
        if (docker image ls --quiet --filter "reference=${image}:latest") { docker image rm $image | Out-Null }
    }
    foreach ($name in '.env', 'fixtures.json', 'identity.yaml', 'pass', 'revision', 'ca.crt') {
        $file = Join-Path $state $name
        if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file }
    }
}

$passFiles = @()
$env:Q01_PASS = 'main'
Assert-Ignored $settings
Assert-Ignored "$state/identity.yaml"
$startedHere = $false
try {
    if ($Command -eq 'Start' -or $dry) {
        if (Test-Path -LiteralPath $stateFile) { throw 'A qualification project already exists. Stop it before restarting.' }
        if (!$dry -and !(Test-Path -LiteralPath $settings)) { throw 'Create server/scratch/q01/.env from server/q01/.env.example.' }
        $label = "label=com.docker.compose.project=$project"
        if ((docker ps -aq --filter $label) -or (docker network ls -q --filter $label) -or
            (docker volume ls -q --filter $label)) {
            throw 'The qualification Docker project name is already in use.'
        }
        New-Item -ItemType Directory -Force -Path $state | Out-Null
        $startedHere = $true
        $fixtures = @{}
        foreach ($key in 'SMOKE_DB_PASSWORD', 'SMOKE_RW', 'SMOKE_MGMT', 'SMOKE_SIGNING', 'SMOKE_MATRIX_RO', 'SMOKE_MATRIX_RW') {
            $fixtures[$key] = New-Secret
        }
        if ($dry) {
            $cookie = [Convert]::ToBase64String([Security.Cryptography.RandomNumberGenerator]::GetBytes(32)).Replace('+', '-').Replace('/', '_')
            @('Q01_TENANT_ID=fixture', 'Q01_CLIENT_ID=q01-fixture', "Q01_CLIENT_SECRET=$(New-Secret)",
                'Q01_MGMT_GROUP=management', 'Q01_VIEW_GROUP=viewer', "Q01_COOKIE_SECRET=$cookie",
                'Q01_SIGN_OUT_URL=https://issuer.q01.test:8443/end-session?post_logout_redirect_uri=https%3A%2F%2Fproxy%3A4180%2F') |
                Set-Content -LiteralPath $settings
        }
        $fixtures | ConvertTo-Json | Set-Content -LiteralPath $stateFile
        Use-Settings
        Build-Images
        Start-Main
        if ($dry) {
            Check-Pass
            $env:Q01_PASS = 'upstream'
            $passFiles = @('-f', "$PSScriptRoot/upstream.yaml")
            Start-Upstream
            Check-Pass
            Write-Receipt dry
        }
    } elseif ($Command -eq 'Stop') {
        if (!(Test-Path -LiteralPath $stateFile)) { throw 'No live qualification project is registered here.' }
        Stop-Stack
    } else {
        Use-Settings
        if ($Command -eq 'Upstream' -or (Get-Content -LiteralPath "$state/pass") -eq 'upstream') {
            $env:Q01_PASS = 'upstream'
            $passFiles = @('-f', "$PSScriptRoot/upstream.yaml")
        }
        switch ($Command) {
            'Upstream' { Start-Upstream }
            'Check' { Check-Pass; Write-Receipt "live-$env:Q01_PASS" }
        }
    }
} catch {
    if ($startedHere) { Stop-Stack; $startedHere = $false }
    throw
} finally {
    if ($dry -and $startedHere) { Stop-Stack }
}
if ($results -match '^FAIL ') { exit 1 }
