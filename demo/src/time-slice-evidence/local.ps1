# SPDX-License-Identifier: Apache-2.0
[CmdletBinding()]
param(
    [ValidateSet('up','test','down','clean')][string]$Action = 'test',
    [string]$Project = 'demo-c-local',
    [int]$BasePort = 18300
)
$ErrorActionPreference = 'Stop'
if ($Action -in 'up','test') {
    & (Join-Path $PSScriptRoot '../../tools/demo_preflight.ps1') -Demo 'time-slice-evidence'
}
& python (Join-Path $PSScriptRoot 'local.py') $Action $Project $BasePort
if ($LASTEXITCODE -ne 0) { throw 'Time-slice evidence workflow failed.' }
