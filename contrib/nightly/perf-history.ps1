# perf-history.ps1: the nightly's memory of past benches (dot-sourced after nightly-lib.ps1).
#
# history.jsonl beside this script holds one line per scene and run: the revision, the SDK pin, the
# setup it was measured under, the load, every run's figures and the verdict. From it each night's
# figures are judged against the scene's level under the same setup. A slowdown is never reported from
# one night's figures alone: the build that set the level, kept under exes\, is measured again in turns
# with tonight's, on the same machine within the same minutes.
#
# Verdicts: good       no slower than the scene's level; can set the level
#           slower     slower than the build that set the level, confirmed side by side
#           busy       something else ran, or the machine was loaded: not judged
#           failed     some of its runs gave no figures: not judged
#           noisy      looked slower, and did not when measured again: not judged
#           unsettled  looked slower, and the side by side runs could not settle it

# What each figure may grow by before it counts as slower: a share of the old figure, and at least
# `least` in its own unit, so a tiny figure's rounding is no regression.
function Get-Limits {
    $limits = [ordered]@{
        mean_ms = @{ share = 0.05; least = 0.05 }
        p95_ms = @{ share = 0.08; least = 0.10 }
        p99_ms = @{ share = 0.15; least = 0.25 }
        hitches = @{ share = 0.5; least = 2 }
        peak_private_mb = @{ share = 0.05; least = 25 }
        startup_s = @{ share = 0.5; least = 1.5 }
    }
    $own = Get-Field $Config 'regression_limits'
    foreach ($name in @($limits.Keys)) {
        $share = Get-Field $own $name
        if ($null -ne $share) { $limits[$name].share = [double]$share }
    }
    $limits
}

# A field of a dictionary or a JSON object alike.
function Get-Value($object, [string]$name) {
    if ($object -is [Collections.IDictionary]) { if ($object.Contains($name)) { return $object[$name] } else { return $null } }
    Get-Field $object $name
}

# The figures of $now above $before by more than the limits, worst first: name, before, now, percent.
function Compare-Figures($now, $before) {
    $limits = Get-Limits
    $slower = @(foreach ($name in $limits.Keys) {
        $new = Get-Value $now $name; $old = Get-Value $before $name
        if ($null -eq $new -or $null -eq $old) { continue }
        $grown = [double]$new - [double]$old
        if ($grown -lt $limits[$name].least -or $grown -lt [double]$old * $limits[$name].share) { continue }
        $percent = if ([double]$old) { [math]::Round($grown / [double]$old * 100, 1) } else { $null }
        [pscustomobject]@{ name = $name; before = [double]$old; now = [double]$new; percent = $percent }
    })
    $slower | Sort-Object { if ($null -eq $_.percent) { 1000 } else { $_.percent } } -Descending
}

function Format-Slower($slower) {
    (@($slower) | ForEach-Object {
        $change = if ($null -eq $_.percent) { '' } else { ' (+{0:0}%)' -f $_.percent }
        '{0} {1:0.##} to {2:0.##}{3}' -f $_.name, $_.before, $_.now, $change
    }) -join ', '
}

# (max - min) / median of the runs' mean frame times: how far one night's runs disagree.
function Get-Spread($values) {
    $values = @($values | Where-Object { $null -ne $_ })
    if ($values.Count -lt 2) { return 0.0 }
    $stats = $values | Measure-Object -Minimum -Maximum
    [math]::Round(($stats.Maximum - $stats.Minimum) / (Get-Median $values), 3)
}

# What else shapes the figures besides our code. Two results compare only where all of it matches.
function Get-MachineSetup {
    $setup = [ordered]@{ machine = [Environment]::MachineName; cpu = $null; gpu = $null; gpu_driver = $null; windows = $null; power_plan = $null }
    try { $setup.cpu = (@(Get-CimInstance Win32_Processor -ErrorAction Stop)[0].Name).Trim() } catch { }
    try {
        # A discrete card, where there is one beside an integrated or a virtual adapter.
        $cards = @(Get-CimInstance Win32_VideoController -ErrorAction Stop | Sort-Object { [double]$_.AdapterRAM } -Descending)
        $setup.gpu = (@($cards | ForEach-Object Name) | Sort-Object) -join ' + '
        $setup.gpu_driver = (@($cards | Sort-Object Name | ForEach-Object DriverVersion)) -join ' + '
    } catch { }
    try { $setup.windows = (Get-CimInstance Win32_OperatingSystem -ErrorAction Stop).Version } catch { }
    try { if ((powercfg.exe /getactivescheme | Out-String) -match '([0-9a-f]{8}-[0-9a-f-]{27})') { $setup.power_plan = $Matches[1] } } catch { }
    $setup
}

function Get-SceneSetup($scene, $machine) {
    $setup = [ordered]@{}
    foreach ($name in $machine.Keys) { $setup[$name] = $machine[$name] }
    $setup.toolchain = $Toolchain
    $setup.window_size = $Config.window_size
    $setup.warmup_seconds = $Config.warmup_seconds
    $setup.measure_seconds = $Config.measure_seconds
    $setup.scene = ($scene | ConvertTo-Json -Compress -Depth 5)
    # The zone's own archives by count and size, so a changed installation is seen.
    $files = @(Get-ChildItem -Path (Join-Path $Config.eq_dir ($scene.zone + '*')) -File -ErrorAction SilentlyContinue)
    $bytes = 0L
    foreach ($file in $files) { $bytes += $file.Length }
    $setup.zone_files = '{0} files, {1} bytes' -f $files.Count, $bytes
    $setup
}

# The names of the setup fields that differ, with both values.
function Compare-Setup($now, $before) {
    $names = if ($now -is [Collections.IDictionary]) { @($now.Keys) } else { @($now.PSObject.Properties | ForEach-Object { $_.Name }) }
    foreach ($name in $names) {
        $old = Get-Value $before $name; $new = Get-Value $now $name
        if ([string]$old -cne [string]$new) { '{0} was "{1}", now "{2}"' -f $name, $old, $new }
    }
}

# Average processor load over a few seconds with nothing of ours running, in percent.
function Get-IdleLoad([int]$samples = 5) {
    try {
        $values = @(for ($i = 0; $i -lt $samples; $i++) {
            [double](Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction Stop).PercentProcessorTime
            Start-Sleep -Seconds 1
        })
        [math]::Round((Get-Median $values), 1)
    } catch { $null }
}

function Get-HistoryFile { Join-Path $Here 'history.jsonl' }

# The scene's records, oldest first. A line that does not read is skipped: a run cut off while
# writing costs that line, not the history.
function Read-History([string]$scene) {
    $file = Get-HistoryFile
    if (-not (Test-Path -LiteralPath $file)) { return }
    foreach ($line in Get-Content -LiteralPath $file -Encoding UTF8) {
        if (-not $line.Trim()) { continue }
        try { $record = $line | ConvertFrom-Json } catch { continue }
        if ((Get-Field $record 'scene') -ceq $scene) { $record }
    }
}

function Add-History($record) {
    $line = ($record | ConvertTo-Json -Compress -Depth 8) + "`n"
    [IO.File]::AppendAllText((Get-HistoryFile), $line, (New-Object Text.UTF8Encoding $false))
}

# The records that still count: those after the last one that accepted a new level.
function Select-Current($history) {
    $current = @()
    foreach ($record in @($history | Where-Object { $_ })) {
        if ((Get-Field $record 'verdict') -eq 'accepted') { $current = @() } else { $current += $record }
    }
    $current
}

# main's last record that was good or a slowdown confirmed side by side. The later nights of an open
# slowdown are left out: they were only compared with it, and could creep on past it.
function Get-LastJudged($current, [string[]]$verdicts) {
    $current | Where-Object {
        (Get-Field $_ 'ref') -eq 'main' -and $verdicts -contains (Get-Field $_ 'verdict') -and
            ((Get-Field $_ 'verdict') -eq 'good' -or (Get-Field $_ 'confirmed' $false))
    } | Select-Object -Last 1
}

# What main's builds did under this setup, oldest first: one mark for every good night, and a firm one
# for a kept build measured side by side when the setup, or the machine under it, had changed. Such a
# change leaves the marks before it behind.
function Get-Marks($current, $setup) {
    $marks = @()
    foreach ($record in @($current)) {
        $verdict = Get-Field $record 'verdict'
        if ((Get-Field $record 'ref') -ne 'main' -or @(Compare-Setup $setup (Get-Field $record 'setup')).Count) { continue }
        if ($verdict -ne 'good' -and -not (Get-Field $record 'confirmed' $false)) { continue }
        if (Get-Field $record 'new_level' $false) { $marks = @() }
        $recheck = Get-Field $record 'recheck'
        if ($recheck -and -not $marks.Count) {
            $marks += [pscustomobject]@{ firm = $true; head = $record.against; network_pin = Get-Field $record 'against_pin'; figures = $recheck.good }
        }
        if ($verdict -eq 'good') {
            $marks += [pscustomobject]@{ firm = $false; head = $record.head; network_pin = Get-Field $record 'network_pin'; figures = $record }
        }
    }
    $marks
}

# The level to hold a scene to, figure by figure: { value; mark }, the mark being the build that set it.
# It is the lowest of the firm marks and of the medians of three marks in a row, so one lucky night does
# not lower it and a real gain does. Until there is either, the first mark is the level. A slow creep is
# so compared with, and measured beside, the build it began from and not last night's.
function Get-Level($marks) {
    $level = [ordered]@{}
    foreach ($name in (Get-Limits).Keys) {
        $known = @($marks | Where-Object { $null -ne (Get-Value $_.figures $name) } |
            ForEach-Object { [pscustomobject]@{ value = [double](Get-Value $_.figures $name); mark = $_ } })
        if (-not $known.Count) { continue }
        $levels = @($known | Where-Object { $_.mark.firm })
        for ($i = 0; $i -le $known.Count - 3; $i++) { $levels += @($known[$i..($i + 2)] | Sort-Object value)[1] }
        $level[$name] = if ($levels.Count) { $levels | Sort-Object value | Select-Object -First 1 } else { $known[0] }
    }
    $level
}

function Get-LevelFigures($level) {
    $figures = [ordered]@{}
    foreach ($name in $level.Keys) { $figures[$name] = $level[$name].value }
    $figures
}

# The commits after $good up to $bad on main's own line, newest first, and the SDK's between their pins.
function Get-Suspects($good, $bad) {
    $suspects = [ordered]@{ good = $good.head; bad = $bad.head; commits = @(); network = $null }
    try {
        $suspects.commits = @((Invoke-Git $Main 'log', '--first-parent', '--format=%h %s', "$($good.head)..$($bad.head)") -split "`r?`n" | Where-Object { $_ })
    } catch { $suspects.error = $_.Exception.Message }
    $from = Get-Value $good 'network_pin'; $to = Get-Value $bad 'network_pin'
    if ($from -and $to -and $from -ne $to) { $suspects.network = "$from..$to" }
    $suspects
}

function Format-Suspects($suspects, [int]$show = 12) {
    $commits = @($suspects.commits)
    $text = 'suspects {0}..{1}, {2} commit{3}' -f $suspects.good, $suspects.bad, $commits.Count, $(if ($commits.Count -eq 1) { '' } else { 's' })
    if ($suspects.network) { $text += ", eq-network $($suspects.network)" }
    if ($commits.Count) { $text += ': ' + (($commits | Select-Object -First $show) -join '; ') }
    if ($commits.Count -gt $show) { $text += '; and {0} more in results.json' -f ($commits.Count - $show) }
    $text
}

function Get-KeptExe([string]$head) { Join-Path $Here "exes\$head\eq-client.exe" }

# Keeps tonight's client for later side by side runs, and of the older ones only those still needed.
function Save-Exe([string]$exe, [string]$head) {
    $kept = Get-KeptExe $head
    if (-not (Test-Path -LiteralPath $kept)) {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $kept) | Out-Null
        Copy-Item -LiteralPath $exe -Destination $kept
    }
    $needed = @($head)
    foreach ($scene in $Config.scenes) {
        $current = @(Select-Current (Read-History $scene.name))
        $needed += Get-Field (Get-LastJudged $current 'slower') 'head'
        # Under tonight's setup and the last good night's: what set the level, and the last three, whose
        # middle one the next night can make the level.
        foreach ($record in @((Get-LastJudged $current 'good'), ($current | Select-Object -Last 1) | Where-Object { $_ })) {
            $marks = @(Get-Marks $current (Get-Field $record 'setup'))
            $needed += @($marks | Select-Object -Last 3 | ForEach-Object { $_.head })
            $level = Get-Level $marks
            $needed += @($level.Keys | ForEach-Object { $level[$_].mark.head })
        }
    }
    Get-ChildItem -LiteralPath (Join-Path $Here 'exes') -Directory | Where-Object { $needed -notcontains $_.Name } |
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}

# Judges side by side runs. Each side is the list of its runs' figures, in the order measured, and the
# n-th of one side ran right beside the n-th of the other.
#   slower     a figure of `now` is over its limit against `good`, and in at least three pairs of four
#   same       none is
#   unsettled  the medians say slower and the pairs do not
function Resolve-SideBySide($goodRuns, $nowRuns) {
    $goodRuns = @($goodRuns); $nowRuns = @($nowRuns)
    $pairs = [math]::Min($goodRuns.Count, $nowRuns.Count)
    $medians = @(foreach ($side in @(, $goodRuns) + @(, $nowRuns)) {
        $middle = [ordered]@{}
        foreach ($name in (Get-Limits).Keys) {
            $values = @($side | ForEach-Object { Get-Value $_ $name } | Where-Object { $null -ne $_ })
            if ($values.Count) { $middle[$name] = Get-Median $values }
        }
        $middle
    })
    $over = @(Compare-Figures $medians[1] $medians[0])
    $steady = @($over | Where-Object {
        $name = $_.name
        $wins = @(for ($i = 0; $i -lt $pairs; $i++) {
            if ([double](Get-Value $nowRuns[$i] $name) -gt [double](Get-Value $goodRuns[$i] $name)) { 1 }
        }).Count
        $wins -ge [math]::Ceiling($pairs * 0.75)
    })
    $verdict = if ($steady.Count) { 'slower' } elseif ($over.Count) { 'unsettled' } else { 'same' }
    [pscustomobject]@{ verdict = $verdict; slower = $steady; good = $medians[0]; now = $medians[1]; pairs = $pairs }
}

# Measures two builds of one scene in turns (good, now, now, good, ...), so whatever drifts on the
# machine meanwhile falls on both. $null runs, and a reason, when it could not.
function Measure-SideBySide([string]$goodExe, [string]$nowExe, $scene, [int]$pairs, [string]$tag = 'recheck') {
    $sides = @{ good = @(); now = @() }
    for ($i = 1; $i -le $pairs; $i++) {
        $order = if ($i % 2) { 'good', 'now' } else { 'now', 'good' }
        foreach ($side in $order) {
            $busy = Wait-Quiet
            if ($busy) { return [pscustomobject]@{ reason = "$busy kept running" } }
            $exe = if ($side -eq 'good') { $goodExe } else { $nowExe }
            $one = Measure-Scene $exe $scene $i "$tag-$side-"
            if (-not $one.ok) { return [pscustomobject]@{ reason = "a run of the $side build gave no figures (exit $($one.exit))" } }
            $busy = Get-Busy
            if ($busy) { return [pscustomobject]@{ reason = "$busy started during a run" } }
            $sides[$side] += $one
        }
    }
    [pscustomobject]@{ reason = $null; good = $sides.good; now = $sides.now }
}

# Judges one scene of tonight's bench and returns its history record. $sideBySide measures two builds
# in turns; the tests pass their own.
function Get-SceneVerdict($figures, $history, $setup, [string]$exe, [scriptblock]$sideBySide) {
    $record = [ordered]@{ scene = $figures.scene; date = $Results.date; started = $Results.started
        ref = $(if ($Results.Contains('ref')) { $Results.ref } else { 'main' })
        head = $Results.head; network_pin = $Results.network_pin; verdict = $null; why = $null }
    foreach ($name in @($script:BenchFields) + 'run_means', 'spread', 'busy_runs', 'idle_load') {
        if ($figures.Contains($name)) { $record[$name] = $figures[$name] }
    }
    $record.setup = $setup

    if ($figures.good -lt $figures.runs) { $record.verdict = 'failed'; $record.why = "$($figures.good) of $($figures.runs) runs gave figures"; return $record }
    if ($record.Contains('busy_runs') -and $record.busy_runs) { $record.verdict = 'busy'; $record.why = "other work during $($record.busy_runs) of $($figures.runs) runs"; return $record }
    $loadLimit = [double](Get-Field $Config 'idle_load_limit' 15)
    if ($record.Contains('idle_load') -and $null -ne $record.idle_load -and $record.idle_load -gt $loadLimit) {
        $record.verdict = 'busy'; $record.why = "the processor was $($record.idle_load)% busy before the runs"; return $record
    }

    $current = @(Select-Current $history)
    $lastGood = Get-LastJudged $current 'good'
    if (-not $lastGood) { $record.verdict = 'good'; $record.why = 'the first result to compare with'; $record.new_level = $true; return $record }
    $level = Get-Level @(Get-Marks $current $setup)
    $slower = @()
    $changed = @()
    if ($level.Count) {
        $slower = @(Compare-Figures $record (Get-LevelFigures $level))
        if (-not $slower.Count) { $record.verdict = 'good'; return $record }
        $against = $level[$slower[0].name].mark
    } else {
        # Nothing was measured under this setup yet: measure beside the build that set the last one's level.
        $changed = @(Compare-Setup $setup $lastGood.setup)
        $last = Get-Level @(Get-Marks $current $lastGood.setup)
        $against = $last[0].mark
    }

    # An open slowdown already has its suspects: say it is still there, unless it got worse again.
    $previous = Get-LastJudged $current 'good', 'slower'
    $isOpen = (Get-Field $previous 'verdict') -eq 'slower'
    $worse = $false
    if ($isOpen) {
        $open = [ordered]@{ since = $previous.since; suspects = $previous.suspects; open = $true }
        if (-not @(Compare-Setup $setup $previous.setup).Count) {
            if (-not @(Compare-Figures $record $previous.recheck.now).Count) {
                $record.verdict = 'slower'; $record.slower = $slower
                foreach ($name in $open.Keys) { $record[$name] = $open[$name] }
                return $record
            }
            $against = $previous
            $worse = $true
        }
    }

    $record.against = $against.head; $record.against_pin = Get-Field $against 'network_pin'
    $goodExe = Get-KeptExe $against.head
    if (-not (Test-Path -LiteralPath $goodExe)) {
        $record.verdict = 'unsettled'; $record.slower = $slower
        $record.why = "the build of $($against.head) is not kept, so nothing to measure beside"
        # With no build and a new setup nothing can compare any more: start again from here.
        if ($changed.Count) { $record.verdict = 'good'; $record.new_level = $true; $record.why = 'a new setup: ' + ($changed -join '; ') }
        return $record
    }
    $runs = & $sideBySide $goodExe $exe
    if ($runs.reason) { $record.verdict = 'unsettled'; $record.slower = $slower; $record.why = $runs.reason; return $record }
    $result = Resolve-SideBySide $runs.good $runs.now
    $record.recheck = [ordered]@{ pairs = $result.pairs; good = $result.good; now = $result.now }
    if ($result.verdict -eq 'unsettled') {
        $record.verdict = 'unsettled'; $record.slower = $slower; $record.why = 'the side by side runs disagree'
    } elseif ($result.verdict -eq 'slower') {
        $record.verdict = 'slower'; $record.confirmed = $true; $record.slower = $result.slower
        if ($isOpen -and -not $worse) {
            # The same open slowdown, only measured again because the setup changed under it.
            foreach ($name in $open.Keys) { $record[$name] = $open[$name] }
        } else {
            $record.since = $record.head; $record.suspects = Get-Suspects $against $record
        }
    } elseif ($worse) {
        # No worse than the build of the open slowdown after all: that one stands.
        $record.verdict = 'slower'; $record.slower = $slower
        foreach ($name in $open.Keys) { $record[$name] = $open[$name] }
    } elseif ($level.Count -and -not @(Compare-Figures $result.now (Get-LevelFigures $level)).Count) {
        $record.verdict = 'noisy'; $record.slower = $slower
        $record.why = "looked slower ($(Format-Slower $slower)) and did not when measured again"
    } elseif ($level.Count -and @($runs.good | Where-Object { @(Compare-Figures $_ (Get-LevelFigures $level)).Count }).Count -lt [math]::Ceiling($result.pairs * 0.75)) {
        $record.verdict = 'unsettled'; $record.slower = $slower
        $record.why = "the build of $($against.head) was slow in some side by side runs and not in others"
    } else {
        # The build that set the level runs like tonight's now, so our code is not what changed.
        $record.verdict = 'good'; $record.new_level = $true
        $record.why = if ($changed.Count) { 'a new setup, and both builds run alike: ' + ($changed -join '; ') }
            else { "the machine changed, not the client: the build of $($against.head) now runs alike ($(Format-Slower $slower))" }
    }
    $record
}

# Judges every scene, keeps the records and the build, and returns the report's lines. A confirmed
# slowdown is a problem; what could not be judged is only said.
function Test-Regressions([string]$exe) {
    $machine = Get-MachineSetup
    $pairs = [int](Get-Field $Config 'recheck_pairs' 4)
    $lines = @()
    $judged = 0
    $records = @(foreach ($figures in $Results.bench) {
        $scene = $Config.scenes | Where-Object { $_.name -ceq $figures.scene } | Select-Object -First 1
        $measure = { param($goodExe, $nowExe) Measure-SideBySide $goodExe $nowExe $scene $pairs }
        # One scene that cannot be judged costs that scene, not the others' records.
        try { Get-SceneVerdict $figures @(Read-History $figures.scene) (Get-SceneSetup $scene $machine) $exe $measure } catch {
            Add-Problem ('the regression check of {0} stopped: {1} {2}' -f $figures.scene, $_.Exception.Message, $_.InvocationInfo.PositionMessage)
        }
    })
    foreach ($record in $records) {
        Add-History $record
        $why = if ($record.why) { ": $($record.why)" } else { '' }
        switch ($record.verdict) {
            'good' { $judged++; if ($record.why) { $lines += "$($record.scene)$why" } }
            'slower' {
                $judged++
                $still = if ($record.Contains('open')) { "still slower since $($record.since)" } else { 'slower, confirmed side by side' }
                Add-Problem ('{0} is {1}: {2}; {3}' -f $record.scene, $still, (Format-Slower $record.slower), (Format-Suspects $record.suspects))
            }
            'unsettled' {
                $looked = if (@($record.slower).Count) { "looked slower ($(Format-Slower $record.slower))" } else { 'has a new setup' }
                $lines += "$($record.scene) $looked and was not settled$why"
            }
            default { $lines += "$($record.scene) not judged$why" }
        }
    }
    $Results.regressions = $records
    Save-Exe $exe $Results.head
    $slowerCount = @($records | Where-Object { $_.verdict -eq 'slower' }).Count
    $Results.regression_lines = @(('Regression check: {0} of {1} scenes judged, {2} slower than its good build.' -f $judged, $records.Count, $slowerCount)) + $lines
}
