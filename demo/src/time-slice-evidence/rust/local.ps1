# SPDX-License-Identifier: Apache-2.0
[CmdletBinding()]
param(
    [ValidateSet('test','stop','clean')][string]$Action = 'test',
    [string]$Project = 'demo-d-rust',
    [int]$Port = 18405
)
$ErrorActionPreference = 'Stop'
& python (Join-Path $PSScriptRoot '../python/local.py') rust $Action $Project $Port --powershell
if ($LASTEXITCODE -ne 0) { throw "Rust walkthrough $Action failed." }
