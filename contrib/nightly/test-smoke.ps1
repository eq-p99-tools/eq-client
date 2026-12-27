# Synthetic control snapshots only. No client or server required.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
. (Join-Path $PSScriptRoot 'nightly-lib.ps1')

function Assert-Equal($got, $want, [string]$what) {
    if ($got -cne $want) { throw "${what}: got '$got', want '$want'" }
}

$failure = [ordered]@{ ok = $false; message = 'synthetic failure' }
Assert-Equal (Format-Smoke $failure) 'FAILED: synthetic failure' 'exception before world entry'
$failure.zone = 'example'
$failure.world_s = 4
Assert-Equal (Format-Smoke $failure) 'FAILED: synthetic failure (reached example after 4 s)' 'failure after entry'
