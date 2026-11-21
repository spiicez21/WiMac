<#
.SYNOPSIS
  WiMac performance regression check: startup, idle CPU and memory of
  wimac-bar, compared with perf/baseline.json.

.DESCRIPTION
  Runs the release wimac-bar against a throwaway data folder (your real
  settings are not touched), so a second bar appears briefly while it runs.
  Every process it starts is stopped by its PID.

  Startup: -Runs warm launches with WIMAC_PROFILE=1; the median of the "first
  frame" and "dock (deferred)" times is used.
  Idle:    one launch, -Warmup seconds to settle (default 70: past the 60 s "away" threshold; don't touch the PC while it runs), then CPU time and memory are
  sampled over -IdleSeconds.

  Exit code 0 = within limits, 1 = regression, 2 = measurement failed.
  This needs a real GPU and desktop session, so it is a local check, not CI.

.EXAMPLE
  pwsh scripts/perf-baseline.ps1               # check against the baseline
  pwsh scripts/perf-baseline.ps1 -Update       # record new baseline values
#>
param(
    [int]$Runs = 5,
    [int]$Warmup = 70,  # > 60 s without input, so the island is in its "away" re-read mode
    [int]$IdleSeconds = 60,
    [switch]$Update,
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$baselineFile = Join-Path $root 'perf/baseline.json'
$exe = Join-Path $root 'target/release/wimac-bar.exe'

if (-not $NoBuild) {
    $cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
    if (-not $cargo) { $cargo = Join-Path $HOME '.cargo/bin/cargo.exe' }
    if (-not (Test-Path $cargo)) { Write-Host 'cargo not found; build first or pass -NoBuild'; exit 2 }
    & $cargo build --release -p wimac-bar --locked
    if ($LASTEXITCODE -ne 0) { Write-Error 'build failed'; exit 2 }
}
if (-not (Test-Path $exe)) { Write-Host "missing $exe"; exit 2 }

function Start-Bar([string]$data, [int]$secs) {
    $err = Join-Path $data 'stderr.txt'
    $p = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden `
        -ArgumentList @('--data-dir', "`"$data`"", '--exit-after-secs', "$secs") `
        -RedirectStandardError $err
    return @{ Process = $p; Err = $err }
}

function Stop-Bar($p) {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
}

function Median([double[]]$v) {
    $s = $v | Sort-Object
    if ($s.Count -eq 0) { return $null }
    if ($s.Count % 2) { return $s[[int][math]::Floor($s.Count / 2)] }
    return ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2
}

$env:WIMAC_PROFILE = '1'
$tmp = Join-Path ([IO.Path]::GetTempPath()) "wimac-perf-$PID"
$first = @(); $dock = @()
try {
    # ---- startup ----
    for ($i = 1; $i -le $Runs; $i++) {
        $data = Join-Path $tmp "run$i"
        New-Item -ItemType Directory -Force $data | Out-Null
        $bar = Start-Bar $data 6
        if (-not $bar.Process.WaitForExit(20000)) { Stop-Bar $bar.Process }
        $text = Get-Content $bar.Err -Raw -ErrorAction SilentlyContinue
        if ($text -match 'first frame in ([\d.]+) ms') { $first += [double]$Matches[1] }
        if ($text -match 'dock \(deferred\)\s+([\d.]+) ms') { $dock += [double]$Matches[1] }
        Write-Host ("run {0}: first frame {1} ms, dock {2} ms" -f $i, $first[-1], $dock[-1])
    }
    if ($first.Count -eq 0) { Write-Host 'no startup timings captured'; exit 2 }

    # ---- idle ----
    $data = Join-Path $tmp 'idle'
    New-Item -ItemType Directory -Force $data | Out-Null
    $bar = Start-Bar $data ($Warmup + $IdleSeconds + 10)
    Start-Sleep -Seconds $Warmup
    $p = Get-Process -Id $bar.Process.Id
    $cpu0 = $p.TotalProcessorTime.TotalMilliseconds
    Start-Sleep -Seconds $IdleSeconds
    $p.Refresh()
    $cpuMs = $p.TotalProcessorTime.TotalMilliseconds - $cpu0
    $workingMb = $p.WorkingSet64 / 1MB
    $privateMb = $p.PrivateMemorySize64 / 1MB
    Stop-Bar $bar.Process
} finally {
    Remove-Item Env:WIMAC_PROFILE -ErrorAction SilentlyContinue
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$cores = [Environment]::ProcessorCount
$measured = [ordered]@{
    first_frame_ms   = [math]::Round((Median $first), 1)
    dock_deferred_ms = if ($dock.Count) { [math]::Round((Median $dock), 1) } else { $null }
    idle_cpu_percent = [math]::Round(100 * $cpuMs / ($IdleSeconds * 1000), 3)  # of one core
    working_set_mb   = [math]::Round($workingMb, 1)
    private_mb       = [math]::Round($privateMb, 1)
}
Write-Host ''
Write-Host ("Measured ({0} logical CPUs; idle CPU is % of one core):" -f $cores)
$measured.GetEnumerator() | ForEach-Object { Write-Host ("  {0,-18} {1}" -f $_.Key, $_.Value) }

$base = Get-Content $baselineFile -Raw | ConvertFrom-Json
if ($Update) {
    foreach ($k in $measured.Keys) { $base.metrics.$k.baseline = $measured[$k] }
    $base.recorded = (Get-Date -Format 'yyyy-MM-dd')
    $base | ConvertTo-Json -Depth 5 | Set-Content $baselineFile -Encoding utf8
    Write-Host "baseline updated: $baselineFile"
    exit 0
}

$failed = $false
Write-Host ''
foreach ($k in $measured.Keys) {
    $m = $base.metrics.$k
    $v = $measured[$k]
    if ($null -eq $v -or $null -eq $m) { continue }
    # Limit: baseline plus a relative tolerance, but never below an absolute floor
    # (tiny baselines like 0.01% CPU would otherwise flag noise).
    $limit = [math]::Max($m.baseline * (1 + $m.tolerance), $m.floor)
    $ok = $v -le $limit
    if (-not $ok) { $failed = $true }
    Write-Host ("  {0,-18} {1,8} <= {2,8}  {3}" -f $k, $v, [math]::Round($limit, 3), $(if ($ok) { 'ok' } else { 'REGRESSION' }))
}
if ($failed) { exit 1 } else { exit 0 }
