# SPDX-License-Identifier: Apache-2.0
# Profile-scoped receipts: 0 passed, 1 failed, 3 required coverage unavailable.
#Requires -Version 7
[CmdletBinding()]
param(
    [switch]$Postgres, [switch]$BlackBox, [switch]$Gates,
    [switch]$MySql, [switch]$All, [string]$ReceiptPath,
    [ValidateRange(0, 65535)][int]$PostgresPort
)
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/tools/validation.ps1"
. "$PSScriptRoot/tools/validation-tiers.ps1"
if ($All) { $Postgres = $BlackBox = $Gates = $MySql = $true }
$selected = @('matrix.offline'); $notRequested = @('measurement')
foreach ($tier in 'Postgres','BlackBox','Gates','MySql') {
    if ((Get-Variable $tier).Value) { $selected += $tier.ToLowerInvariant() }
    else { $notRequested += $tier.ToLowerInvariant() }
}
Push-Location $PSScriptRoot
try {
    New-ValidationRun ($selected -join '+') $PSScriptRoot $ReceiptPath -NotRequested $notRequested
    Add-MatrixValidationTiers $Postgres $BlackBox $Gates $MySql $PostgresPort
    $code = Invoke-ValidationRun
} catch {
    Write-Error 'Matrix validation could not initialize; no successful receipt.' -ErrorAction Continue
    $code = 1
} finally { Pop-Location }
exit $code
