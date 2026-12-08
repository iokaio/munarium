# SPDX-License-Identifier: Apache-2.0
# localdeploy.ps1 — build and run the full munarium stack on local Docker Desktop:
# the munarium-server container + a PostgreSQL (pgvector) container with
# PERSISTENT storage (named volumes server_pgdata / server_objects survive
# restarts and redeploys). No Azure involved.
#
#   .\localdeploy.ps1                 # build + deploy server & postgres
#   .\localdeploy.ps1 -Gateway       # + the Envoy gateway plane container
#   .\localdeploy.ps1 -NoBuild       # redeploy without rebuilding the image
#   .\localdeploy.ps1 -Down          # stop the stack (volumes/data KEPT)
#   .\localdeploy.ps1 -Down -Purge   # stop AND delete the persistent volumes
#
# Default host ports avoid this machine's conflicts (8080 in use, 8443
# Windows-reserved). Override with -HttpPort/-GrpcPort/-OpsPort/-GatewayPort.

param(
    [switch]$Gateway,
    [switch]$NoBuild,
    [switch]$Down,
    [switch]$Purge,
    [int]$HttpPort = 18080,
    [int]$GrpcPort = 15051,
    [int]$OpsPort = 19090,
    [int]$GatewayPort = 18443
)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

$env:MUNARIUM_HOST_HTTP = $HttpPort
$env:MUNARIUM_HOST_GRPC = $GrpcPort
$env:MUNARIUM_HOST_OPS = $OpsPort
$env:MUNARIUM_HOST_GATEWAY = $GatewayPort
$composeArgs = @('--profile', 'gateway')   # include profile so Down covers envoy too

try {
    if ($Down) {
        Write-Host '== stopping local stack' -ForegroundColor Cyan
        if ($Purge) {
            docker compose @composeArgs down -v
            Write-Host 'stack stopped; persistent volumes DELETED' -ForegroundColor Yellow
        } else {
            docker compose @composeArgs down
            Write-Host 'stack stopped; data kept in volumes server_pgdata / server_objects' -ForegroundColor Green
        }
        return
    }

    if (-not $NoBuild) {
        Write-Host '== building munarium-server image (musl -> distroless)' -ForegroundColor Cyan
        docker compose build munarium-server
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    $services = @('postgres', 'tls-init', 'munarium-server')
    Write-Host "== deploying: $($services -join ', ')$(if ($Gateway) { ', envoy' })" -ForegroundColor Cyan
    if ($Gateway) {
        docker compose --profile gateway up -d
    } else {
        docker compose up -d @services
    }
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    # wait for the server to answer (postgres health and the certificate set
    # are compose dependencies). The ops port stays plain HTTP in 1.6.0, so
    # the probe needs no trust configuration; REST serves HTTPS.
    $deadline = (Get-Date).AddSeconds(90)
    do {
        Start-Sleep -Seconds 2
        try { $ok = (Invoke-WebRequest "http://localhost:$OpsPort/healthz" -TimeoutSec 3).StatusCode -eq 200 }
        catch { $ok = $false }
    } until ($ok -or (Get-Date) -gt $deadline)
    if (-not $ok) {
        docker compose logs munarium-server --tail 15
        Write-Error "server did not answer on http://localhost:$OpsPort/healthz"
    }
    # The generated CA, for curl, mmctl and the SDKs on this host (the
    # directory is git-ignored; it holds no key).
    New-Item -ItemType Directory -Force munarium-tls | Out-Null
    docker compose cp tls-init:/home/nonroot/set/ca.crt munarium-tls/ca.crt | Out-Null

    Write-Host ''
    Write-Host 'LOCAL STACK UP' -ForegroundColor Green
    Write-Host "  REST          https://localhost:$HttpPort       (docs: /docs, spec: /openapi.json)"
    Write-Host "  direct gRPC   localhost:$GrpcPort               (TLS; grpcurl -cacert munarium-tls/ca.crt ... list)"
    Write-Host "  trust         server/munarium-tls/ca.crt        (the generated CA; MUNARIUMCTL_CA_BUNDLE_FILE)"
    if ($Gateway) {
        Write-Host "  gateway       https://localhost:$GatewayPort  (REST + gRPC on one port, content-type routed)"
    }
    Write-Host "  postgres      localhost:5433 (postgres://munarium:munarium-dev@localhost:5433/munarium)"
    Write-Host "  auth          Authorization: Bearer devtoken    (tenant dev-tenant, rw)"
    Write-Host "  data          persisted in volumes server_pgdata / server_objects"
    Write-Host ''
    Write-Host 'try it:'
    # Windows curl.exe (Schannel) also asks for revocation status, which a private
    # CA cannot answer; --ssl-no-revoke skips only that lookup. The chain and the
    # host name are still verified against ca.crt.
    Write-Host "  curl.exe --ssl-no-revoke --cacert munarium-tls/ca.crt https://localhost:$HttpPort/version"
} finally {
    'MUNARIUM_HOST_HTTP', 'MUNARIUM_HOST_GRPC', 'MUNARIUM_HOST_OPS', 'MUNARIUM_HOST_GATEWAY' |
        ForEach-Object { Remove-Item "Env:$_" -ErrorAction SilentlyContinue }
}
