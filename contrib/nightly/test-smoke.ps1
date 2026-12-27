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

$before = '{"instance":"one","world":{"admission_id":7},"revision":4,"camp_completion":null}' | ConvertFrom-Json
$request = [ordered]@{ instance = 'one'; id = 8 }
function Closed-Status {
    '{
        "instance":"one", "revision":21, "client_state":"closed",
        "last_request":{"id":8,"outcome":"accepted","code":"start_queued","run_id":12},
        "run":{"id":12,"origin":"control","total_steps":4,"completed_steps":3,"phase":"stopped"},
        "camp_completion":{"admission_id":7,"destination":"character_select","evidence":"logout_reply"}
    }' | ConvertFrom-Json
}

Assert-Equal (Get-SmokeCamp $before $request (Closed-Status)) 'logout_reply' 'matching reply and shutdown'
Assert-Equal (Get-SmokeCamp $before $request $null) 'no fresh status for this launch' 'missing file'
foreach ($evidence in 'local_deadline_without_reply', 'server_closed_without_reply') {
    $status = Closed-Status
    $status.camp_completion.evidence = $evidence
    Assert-Equal (Get-SmokeCamp $before $request $status) $evidence 'unconfirmed camp'
}

foreach ($change in @(
    { $status.instance = 'two' }
    { $status.revision = $before.revision }
    { $status.last_request.id = 9 }
    { $status.last_request.outcome = 'rejected' }
    { $status.last_request.code = 'unexpected' }
    { $status.last_request.run_id = 11 }
    { $status.last_request = $null }
    { $status.run = $null }
    { $status.run.origin = 'other' }
    { $status.run.completed_steps = 2 }
    { $status.run.total_steps = 5 }
    { $status.camp_completion.admission_id = 6 }
    { $status.camp_completion.destination = 'desktop' }
    { $status.camp_completion.evidence = 'unknown' }
    { $status.camp_completion = $null }
    { $status.client_state = 'open' }
)) {
    $status = Closed-Status
    & $change
    if ((Get-SmokeCamp $before $request $status) -eq 'logout_reply') { throw "false confirmation after $change" }
}
$status = Closed-Status
$before.camp_completion = $status.camp_completion
Assert-Equal (Get-SmokeCamp $before $request $status) 'uncertain starting admission' 'stale completion'
