# bisect-script.ps1: runs a bisect's -Script reproducer. PowerShell itself exits 1 when a script throws
# or does not parse, and 1 means "the defect": here such a broken setup exits 125, "cannot judge".
param([Parameter(Mandatory)][string]$Script)
$ErrorActionPreference = 'Stop'
$global:LASTEXITCODE = 0
try {
    & $Script
    $done = $?
} catch {
    [Console]::Error.WriteLine("The script stopped: $($_ | Out-String)")
    exit 125
}
# A script that ends without `exit` is fine, whatever its last program returned.
if ($done) { exit 0 }
exit $LASTEXITCODE
