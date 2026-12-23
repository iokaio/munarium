# SPDX-License-Identifier: Apache-2.0
[CmdletBinding()]
param(
    [ValidateSet('test','stop','clean')][string]$Action = 'test',
    [string]$Project = 'demo-d-python',
    [int]$Port = 18400
)
$ErrorActionPreference = 'Stop'
& python (Join-Path $PSScriptRoot 'local.py') python $Action $Project $Port --powershell
if ($LASTEXITCODE -ne 0) { throw "Python walkthrough $Action failed." }
