<#
.SYNOPSIS
Runs the checks a change must pass before it is pushed or handed off for review.

.DESCRIPTION
Runs rustfmt, strict Clippy on every target (tests included) and rustdoc with
the routine Windows toolchain and the same flags as the CI workflows and the
review gates. When anything under tools/agent-trainer changed (or when -Trainer
is passed), also runs ruff lint/format checks and the CPU-only pytest suite for
tools/agent-trainer without using a GPU. It stops at the first failure. Its last
line names what it checked: HEAD, the index tree and whether the working tree
had other changes.

The pre-push hook in .githooks runs it. Install the hook once per clone:

    git config core.hooksPath .githooks

Run it by hand before handing off a patch:

    pwsh -NoProfile -File contrib/check.ps1

The checks use the checkout's usual target folder (CARGO_TARGET_DIR or the
.cargo configuration), so a warm folder makes a run take minutes.

.PARAMETER Toolchain
The rustup toolchain. The routine gates use 1.99.0.

.PARAMETER Test
Also run the workspace tests, as the full gates do.

.PARAMETER SkipDocs
Leave out rustdoc.

.PARAMETER Trainer
Force running the tools/agent-trainer ruff and CPU pytest checks even when
nothing under tools/agent-trainer changed.

.PARAMETER TrainerBase
Optional git ref used to detect committed changes under tools/agent-trainer.
Defaults to origin/main, falling back to main.
#>
[CmdletBinding()]
param(
    [string]$Toolchain = '1.99.0',
    [switch]$Test,
    [switch]$SkipDocs,
    [switch]$Trainer,
    [string]$TrainerBase
)

$ErrorActionPreference = 'Stop'

function Test-TrainerChanged {
    param([string]$BaseRef)

    if ($Trainer) { return $true }

    $status = @(& git status --porcelain -- tools/agent-trainer | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($LASTEXITCODE -ne 0) { return $true }
    if ($status.Count -gt 0) { return $true }

    if ($BaseRef) {
        & git rev-parse --verify --quiet "$BaseRef^{commit}" *> $null
        if ($LASTEXITCODE -ne 0) {
            Write-Host "CHECK FAILED: -TrainerBase '$BaseRef' is not a valid git commit."
            exit 1
        }
        $candidates = @($BaseRef)
    }
    else {
        $candidates = @('origin/main', 'main')
    }

    foreach ($ref in $candidates) {
        & git rev-parse --verify --quiet "$ref^{commit}" *> $null
        if ($LASTEXITCODE -eq 0) {
            $oldEap = $ErrorActionPreference
            $ErrorActionPreference = 'Continue'
            try {
                $mbLines = @(& git merge-base $ref HEAD 2>$null)
                $mbCode = $LASTEXITCODE
            }
            finally {
                $ErrorActionPreference = $oldEap
            }
            if ($mbCode -eq 0 -and $mbLines.Count -gt 0 -and -not [string]::IsNullOrWhiteSpace($mbLines[0])) {
                $diff = @(& git diff --name-only "$($mbLines[0].Trim())..HEAD" -- tools/agent-trainer | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
                if ($LASTEXITCODE -ne 0) { return $true }
                return $diff.Count -gt 0
            }
        }
    }

    # A release builds from a checkout without branches and must not need uv.
    Write-Host 'No main branch to compare with: tools/agent-trainer is not checked. Use -Trainer to check it.'
    return $false
}

$root = (& git -C $PSScriptRoot rev-parse --show-toplevel).Trim()
Set-Location $root

$runTrainer = Test-TrainerChanged -BaseRef $TrainerBase

# The same commands as .github/workflows/ci.yml and lint.yml. The movement
# crate is linted alone too, because the workspace build turns on features it
# does not have by itself.
$steps = [System.Collections.Generic.List[object]]::new()
$steps.Add(@{ Name = 'rustfmt'; Runner = 'cargo'; Args = @('fmt', '--all', '--check') })
$steps.Add(@{ Name = 'clippy'; Runner = 'cargo'; Args = @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings') })
$steps.Add(@{ Name = 'clippy eq-client-movement'; Runner = 'cargo'; Args = @('clippy', '-p', 'eq-client-movement', '--all-targets', '--locked', '--', '-D', 'warnings') })
if (-not $SkipDocs) {
    $steps.Add(@{ Name = 'rustdoc'; Runner = 'cargo'; Args = @('doc', '--workspace', '--no-deps', '--locked'); DocFlags = $true })
}
if ($Test) {
    $steps.Add(@{ Name = 'tests'; Runner = 'cargo'; Args = @('test', '--workspace', '--locked') })
    $steps.Add(@{ Name = 'tests eq-client-movement'; Runner = 'cargo'; Args = @('test', '-p', 'eq-client-movement', '--locked') })
}
if ($runTrainer) {
    $trainerDir = Join-Path $root 'tools/agent-trainer'
    $steps.Add(@{ Name = 'trainer ruff check'; Runner = 'uv'; WorkingDir = $trainerDir; Args = @('run', '--locked', 'ruff', 'check', '.') })
    $steps.Add(@{ Name = 'trainer ruff format'; Runner = 'uv'; WorkingDir = $trainerDir; Args = @('run', '--locked', 'ruff', 'format', '--check', '.') })
    $steps.Add(@{ Name = 'trainer pytest'; Runner = 'uv'; WorkingDir = $trainerDir; Args = @('run', '--locked', 'pytest', '-m', 'not gpu'); NoGpu = $true })
}

& rustup run $Toolchain cargo clippy --version *> $null
if ($LASTEXITCODE -ne 0) {
    Write-Host "CHECK FAILED: Rust $Toolchain with Clippy is not installed. Install it with:"
    Write-Host "  rustup toolchain install $Toolchain --profile minimal -c clippy,rustfmt"
    exit 1
}

if ($runTrainer -and -not (Get-Command uv -ErrorAction SilentlyContinue)) {
    Write-Host "CHECK FAILED: uv is not installed (needed to check tools/agent-trainer). Install it and run:"
    Write-Host "  cd tools/agent-trainer; uv sync --locked"
    exit 1
}

foreach ($step in $steps) {
    $oldDocFlags = $env:RUSTDOCFLAGS
    $oldCuda = $env:CUDA_VISIBLE_DEVICES
    if ($step.DocFlags) { $env:RUSTDOCFLAGS = '-D warnings' }
    if ($step.NoGpu) {
        # PowerShell deletes an env var when assigned '', so use '-1' to hide all CUDA devices.
        $env:CUDA_VISIBLE_DEVICES = '-1'
    }
    $pushed = $false
    try {
        if ($step.WorkingDir) {
            Push-Location $step.WorkingDir
            $pushed = $true
        }
        if ($step.Runner -eq 'uv') {
            Write-Host "== $($step.Name): uv $($step.Args -join ' ') (in tools/agent-trainer)"
            & uv @($step.Args)
            $code = $LASTEXITCODE
        }
        else {
            Write-Host "== $($step.Name): cargo +$Toolchain $($step.Args -join ' ')"
            & cargo "+$Toolchain" @($step.Args)
            $code = $LASTEXITCODE
        }
    }
    finally {
        if ($pushed) { Pop-Location }
        if ($step.DocFlags) { $env:RUSTDOCFLAGS = $oldDocFlags }
        if ($step.NoGpu) { $env:CUDA_VISIBLE_DEVICES = $oldCuda }
    }
    if ($code -ne 0) {
        Write-Host "CHECK FAILED at $($step.Name) (exit $code)."
        exit $code
    }
}

$head = (& git rev-parse HEAD).Trim()
$tree = (& git write-tree).Trim()
& git diff --quiet
$unstaged = $LASTEXITCODE -ne 0
$untracked = @(& git ls-files --others --exclude-standard).Count -gt 0
$worktree = if ($unstaged -or $untracked) {
    'WORKING TREE DIFFERS FROM THE INDEX (unstaged or untracked files were checked too)'
} else { 'working tree same as the index' }
$names = ($steps | ForEach-Object { $_.Name }) -join ', '
Write-Host "CHECK PASSED ($names) with Rust $Toolchain on HEAD $head, index tree $tree, $worktree."
