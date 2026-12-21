# test-perf.ps1: checks of perf-history.ps1's and bisect-lib.ps1's judgement on made-up figures. No
# client, build or EverQuest installation needed:  pwsh -File contrib/nightly/test-perf.ps1
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2
$Here = Join-Path ([IO.Path]::GetTempPath()) "eq-perf-test-$PID"
New-Item -ItemType Directory -Force -Path $Here | Out-Null
$Main = $Here
$Toolchain = 'test'
$Config = '{"window_size":"1x1","warmup_seconds":1,"measure_seconds":1,"eq_dir":".","scenes":[{"name":"s","zone":"none"}]}' | ConvertFrom-Json
$Results = $null
. (Join-Path $PSScriptRoot 'nightly-lib.ps1')
. (Join-Path $PSScriptRoot 'perf-history.ps1')
. (Join-Path $PSScriptRoot 'bisect-lib.ps1')
# No repository here: name the range only.
function Get-Suspects($good, $bad) { [ordered]@{ good = $good.head; bad = $bad.head; commits = @(); network = $null } }

$script:failed = 0
function Assert-Equal($got, $want, [string]$what) {
    if ("$got" -ceq "$want") { "ok    $what" } else { $script:failed++; "FAIL  ${what}: got '$got', want '$want'" }
}

function New-Runs([double[]]$means) { @($means | ForEach-Object { [ordered]@{ mean_ms = $_; p99_ms = $_ * 1.5; hitches = 0; peak_private_mb = 1000 } }) }

$setup = [ordered]@{ machine = 'pc'; gpu_driver = '1' }
$noRecheck = { throw 'measured side by side without a reason to' }

# One night: judges $mean, records it, and returns the record. Every build is kept.
function Test-Night([string]$head, [double]$mean, [scriptblock]$recheck = $noRecheck, $with = @{}, $on = $setup) {
    $script:Results = [ordered]@{ date = 'd'; started = 't'; head = $head; network_pin = 'p' }
    $kept = Get-KeptExe $head
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $kept) | Out-Null
    Set-Content -LiteralPath $kept -Value 'x'
    $figures = [ordered]@{ scene = 's'; runs = 5; good = 5; busy_runs = 0; mean_ms = $mean; p99_ms = $mean * 1.5; hitches = 0; peak_private_mb = 1000 }
    foreach ($name in $with.Keys) { $figures[$name] = $with[$name] }
    $record = Get-SceneVerdict $figures @(Read-History 's') $on 'tonight.exe' $recheck
    Add-History $record
    $record
}
function New-Recheck([double[]]$good, [double[]]$now) {
    $runs = [pscustomobject]@{ reason = $null; good = (New-Runs $good); now = (New-Runs $now) }
    { param($goodExe, $nowExe) $global:EqPerfBeside = $goodExe; $runs }.GetNewClosure()
}

try {
    Assert-Equal (Test-Night 'a1' 2.50).verdict 'good' 'the first night sets the level'
    Assert-Equal (Test-Night 'a2' 2.54).verdict 'good' 'a night within the limits is good, with no recheck'
    Assert-Equal (Test-Night 'a3' 3.10 $noRecheck @{ busy_runs = 1 }).verdict 'busy' 'a night with other work is not judged'
    Assert-Equal (Test-Night 'a3' 3.10 $noRecheck @{ idle_load = 60 }).verdict 'busy' 'nor one on a loaded machine'
    Assert-Equal (Test-Night 'a3' 3.10 $noRecheck @{ good = 4 }).verdict 'failed' 'nor one with a run missing'

    $night = Test-Night 'a4' 2.80 (New-Recheck 2.5, 2.52, 2.51, 2.5 2.52, 2.5, 2.53, 2.51)
    Assert-Equal $night.verdict 'noisy' 'a slow night that does not repeat is noise'
    $night = Test-Night 'a5' 2.80 (New-Recheck 2.5, 2.9, 2.5, 2.9 2.8, 2.8, 2.8, 2.8)
    Assert-Equal $night.verdict 'unsettled' 'runs that disagree settle nothing'
    $night = Test-Night 'a6' 2.80 (New-Recheck 2.5, 2.52, 2.51, 2.5 2.8, 2.81, 2.8, 2.79)
    Assert-Equal $night.verdict 'slower' 'a slowdown that repeats side by side is one'
    Assert-Equal ('{0}..{1}' -f $night.suspects.good, $night.suspects.bad) 'a2..a6' 'its suspects start at the last comparable good build'
    Assert-Equal ($global:EqPerfBeside -match 'a2') 'True' 'and it was measured beside that build'
    $night = Test-Night 'a7' 2.81
    Assert-Equal "$($night.verdict) $($night.since) $($night.open)" 'slower a6 True' 'the next night it is still open, with no second recheck'
    Assert-Equal $night.suspects.bad 'a6' 'and keeps its suspects'
    $night = Test-Night 'a8' 3.10 (New-Recheck 2.8, 2.8, 2.8, 2.8 2.8, 2.81, 2.8, 2.8)
    Assert-Equal "$($night.verdict) $($night.since)" 'slower a6' 'a worse night that does not repeat leaves it as it was'
    $night = Test-Night 'a9' 3.10 (New-Recheck 2.8, 2.8, 2.8, 2.8 3.1, 3.1, 3.1, 3.1)
    Assert-Equal ('{0}..{1}' -f $night.suspects.good, $night.suspects.bad) 'a7..a9' 'a second slowdown has its own suspects'
    Assert-Equal (Test-Night 'b1' 2.52).verdict 'good' 'a fix closes it'

    Test-Night 'b1x' 2.80 (New-Recheck 2.5, 2.5, 2.5, 2.5 2.8, 2.8, 2.8, 2.8) | Out-Null
    Save-Exe (Get-KeptExe 'b1x') 'tonight'
    Assert-Equal ((Get-ChildItem (Join-Path $Here 'exes') | Sort-Object Name | ForEach-Object Name) -join ' ') 'b1 b1x tonight' 'only the builds still needed are kept'
    Add-History ([ordered]@{ scene = 's'; verdict = 'accepted' })
    Test-Night 'b1' 2.52 | Out-Null

    $driver = [ordered]@{ machine = 'pc'; gpu_driver = '2' }
    $night = Test-Night 'b2' 2.80 (New-Recheck 2.8, 2.8, 2.8, 2.8 2.8, 2.81, 2.8, 2.8) @{} $driver
    Assert-Equal "$($night.verdict) $($night.new_level)" 'good True' 'a new driver that slows both builds is no regression'
    Assert-Equal (Test-Night 'b3' 2.82 $noRecheck @{} $driver).verdict 'good' 'and sets a new level'
    Assert-Equal (Test-Night 'b3x' 2.50).verdict 'good' 'back on the old driver, its old level still counts'
    $driver = [ordered]@{ machine = 'pc'; gpu_driver = '3' }
    $night = Test-Night 'b4' 3.10 (New-Recheck 2.8, 2.8, 2.8, 2.8 3.1, 3.1, 3.1, 3.1) @{} $driver
    Assert-Equal $night.verdict 'slower' 'a slowdown on the night of a new driver is still found'
    Add-History ([ordered]@{ scene = 's'; verdict = 'accepted' })
    Assert-Equal (Test-Night 'b5' 3.10 $noRecheck @{} $driver).verdict 'good' 'an accepted slowdown is the new level'

    # A creep of 1.5% a night is measured from where it began.
    Add-History ([ordered]@{ scene = 's'; verdict = 'accepted' })
    $mean = 2.5; $found = $null
    for ($i = 1; $i -le 8 -and -not $found; $i++) {
        $night = Test-Night "c$i" $mean (New-Recheck 2.5, 2.5, 2.5, 2.5 $mean, $mean, $mean, $mean)
        if ($night.verdict -eq 'slower') { $found = $i }
        $mean *= 1.015
    }
    Assert-Equal ([bool]$found) 'True' 'a slow creep is found too'

    Add-Content -LiteralPath (Get-HistoryFile) -Value '{"scene":"s","verd'
    Assert-Equal (@(Read-History 's').Count -gt 20) 'True' 'a line cut off while writing costs only itself'

    # The bisect's walk, on a line of twelve commits whose eighth brought the defect.
    function Save-State { }
    $line = @(1..12 | ForEach-Object { '{0:x8}' -f $_ })
    function Start-Walk([scriptblock]$ask) {
        $script:asked = @()
        $script:ask = $ask
        $script:State = [ordered]@{ reproducer = [ordered]@{ scene = $null; test = 't'; repeats = 1 }; good = '00000000'; bad = $line[-1]
            line = $line; answers = [ordered]@{}; controls = $null; outcome = $null; why = $null; first_bad = $null; range = $null }
        Invoke-Search
    }
    function Test-Revision([string]$sha, [int]$times) { $script:asked += $sha; New-Answer (& $script:ask ([Convert]::ToInt32($sha, 16))) 'made up' }
    $Deadline = $null
    $code = Start-Walk { param($n) if ($n -ge 8) { 'bad' } else { 'good' } }
    Assert-Equal "$code $($State.first_bad)" '0 00000008' 'the walk finds the first bad commit'
    Assert-Equal ($asked.Count -le 8) 'True' 'in few steps'
    $code = Start-Walk { param($n) if ($n -eq 7) { 'skip' } elseif ($n -ge 8) { 'bad' } else { 'good' } }
    Assert-Equal "$code $($State.range.good)..$($State.range.bad)" '3 00000006..00000008' 'a revision that cannot be asked beside it leaves a range'
    $code = Start-Walk { param($n) if ($n -eq 6) { 'skip' } elseif ($n -ge 8) { 'bad' } else { 'good' } }
    Assert-Equal "$code $($State.first_bad)" '0 00000008' 'one elsewhere does not matter'
    $code = Start-Walk { param($n) 'bad' }
    Assert-Equal "$code $($State.outcome)" '4 no stable ends' 'a good end that fails stops it'
    $code = Start-Walk { param($n) if ($n -eq 12) { 'noisy' } else { 'good' } }
    Assert-Equal "$code $($State.outcome)" '4 no stable ends' 'so does a bad end that comes and goes'
    $code = Start-Walk { param($n) if ($n -in 0, 12) { if ($n) { 'bad' } else { 'good' } } else { 'missing' } }
    Assert-Equal "$code $($State.outcome)" '5 stopped' 'missing assets stop it, and blame no commit'
    Assert-Equal $State.first_bad '' 'nor name one'
    $code = Start-Walk { param($n) if ($n -eq 8 -and @($script:asked | Where-Object { $_ -eq '00000008' }).Count -gt 1) { 'good' } elseif ($n -ge 8) { 'bad' } else { 'good' } }
    Assert-Equal "$code $($State.outcome)" '3 range' 'an answer that does not repeat names no commit'
    $Deadline = (Get-Date).AddMinutes(-1)
    $code = Start-Walk { param($n) if ($n -ge 8) { 'bad' } else { 'good' } }
    Assert-Equal "$code $($State.range.good)..$($State.range.bad)" '5 00000000..0000000c' 'out of time it gives the range so far'

    Assert-Equal (Resolve-Measured ([ordered]@{ mine = 2.52; control = 2.5 }) 0.1) 'good' 'near the good end'
    Assert-Equal (Resolve-Measured ([ordered]@{ mine = 2.74; control = 2.5 }) 0.1) 'bad' 'near the bad end'
    Assert-Equal (Resolve-Measured ([ordered]@{ mine = 2.62; control = 2.5 }) 0.1) 'noisy' 'halfway is neither'
} finally { Remove-Item -LiteralPath $Here -Recurse -Force }
if ($script:failed) { "$($script:failed) failed"; exit 1 }
'all passed'
