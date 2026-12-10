<#
.SYNOPSIS
  End-to-end smoke tests of the release binaries on a clean Windows machine.

.DESCRIPTION
  Runs WiMac for real: lifecycle, single instance, crash recovery, safe mode,
  config recovery, taskbar hide/restore, silent install and uninstall,
  modules, every UI demo scene, and an idle soak. Each test uses a throwaway
  data folder. Meant for CI (.github/workflows/smoke.yml): the install test
  writes to this user's HKCU and Start menu (then removes it), and the
  taskbar test hides the taskbar for a few seconds.

  Exit code 0 when every test passes, 1 otherwise. A Markdown summary is
  written to $env:GITHUB_STEP_SUMMARY when set.
#>
param([string]$Bin = "target/release")
$ErrorActionPreference = 'Stop'
$Bin = (Resolve-Path $Bin).Path
$core = Join-Path $Bin 'wimac.exe'
$barExe = Join-Path $Bin 'wimac-bar.exe'
$results = New-Object System.Collections.Generic.List[object]

Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Shell {
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
}
"@

function Check([string]$test, [string]$what, [bool]$ok, [string]$detail = '') {
    $results.Add([pscustomobject]@{ Test = $test; Check = $what; Ok = $ok; Detail = $detail })
    $mark = if ($ok) { 'PASS' } else { 'FAIL' }
    Write-Host ("[{0}] {1}: {2} {3}" -f $mark, $test, $what, $detail)
}

function Until([scriptblock]$cond, [int]$seconds = 10) {
    $deadline = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $deadline) {
        if (& $cond) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return [bool](& $cond)
}

function Procs([string]$name) { @(Get-Process -Name $name -ErrorAction SilentlyContinue) }
function NewData([string]$name, [string]$config = "version = 1`n") {
    $d = Join-Path ([IO.Path]::GetTempPath()) ("wimac-smoke-$name-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
    New-Item -ItemType Directory -Force $d | Out-Null
    Set-Content (Join-Path $d 'config.toml') $config -NoNewline
    return $d
}
function StartCore([string]$data, [string[]]$extra = @()) {
    Start-Process -FilePath $core -ArgumentList (@('--data-dir', "`"$data`"") + $extra) -PassThru
}
function RunCore([string]$data, [string[]]$extra) {
    (Start-Process -FilePath $core -ArgumentList (@('--data-dir', "`"$data`"") + $extra) -PassThru -Wait).ExitCode
}
function StopAll {
    foreach ($n in 'wimac', 'wimac-bar', 'wimac-pomodoro') {
        Get-Process -Name $n -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    Until { (Procs 'wimac').Count -eq 0 -and (Procs 'wimac-bar').Count -eq 0 } 10 | Out-Null
}
function TaskbarVisible { [Shell]::IsWindowVisible([Shell]::FindWindow('Shell_TrayWnd', $null)) }

StopAll

# 1. Lifecycle and single instance -------------------------------------------
$d = NewData 'life'
$p = StartCore $d
Check 'lifecycle' 'core starts the bar' (Until { (Procs 'wimac-bar').Count -eq 1 } 15)
Check 'lifecycle' 'second core refused (exit 3)' ((RunCore $d @()) -eq 3)
Check 'lifecycle' '--quit succeeds (exit 0)' ((RunCore $d @('--quit')) -eq 0)
Check 'lifecycle' 'core and bar exit after --quit' (Until { (Procs 'wimac').Count -eq 0 -and (Procs 'wimac-bar').Count -eq 0 } 15)
Check 'lifecycle' '--quit with nothing running (exit 4)' ((RunCore $d @('--quit')) -eq 4)
StopAll

# 2. Crash recovery -----------------------------------------------------------
$d = NewData 'crash'
$p = StartCore $d
$started = Until { (Procs 'wimac-bar').Count -eq 1 } 15
$first = (Procs 'wimac-bar' | Select-Object -First 1).Id
if ($started) { Stop-Process -Id $first -Force }
Check 'crash' 'bar restarted after being killed' (Until { $n = Procs 'wimac-bar'; $n.Count -eq 1 -and $n[0].Id -ne $first } 15)
Check 'crash' 'core survived' ((Procs 'wimac').Count -eq 1)
RunCore $d @('--quit') | Out-Null
StopAll

# 3. Safe mode ----------------------------------------------------------------
$d = NewData 'safe'
$p = StartCore $d @('--safe-mode')
Start-Sleep -Seconds 4
Check 'safe-mode' 'core runs' ((Procs 'wimac').Count -eq 1)
Check 'safe-mode' 'no bar in safe mode' ((Procs 'wimac-bar').Count -eq 0)
RunCore $d @('--quit') | Out-Null
StopAll

# 4. Corrupt configuration -----------------------------------------------------
$d = NewData 'corrupt' "%%% this is not toml [[[`n"
$p = StartCore $d
Check 'config' 'starts with a corrupt config' (Until { (Procs 'wimac-bar').Count -eq 1 } 15)
$after = Get-Content (Join-Path $d 'config.toml') -Raw -ErrorAction SilentlyContinue
Check 'config' 'config recovered to a valid file' ($after -match 'version\s*=\s*1') ($after.Substring(0, [Math]::Min(40, $after.Length)) -replace "`n", ' ')
RunCore $d @('--quit') | Out-Null
StopAll

# 5. Taskbar hide and restore --------------------------------------------------
$d = NewData 'taskbar' "version = 1`n[general]`nhide_taskbar = true`n"
$before = TaskbarVisible
$p = StartCore $d
Check 'taskbar' 'hidden while WiMac runs' (Until { -not (TaskbarVisible) } 15) "visible before: $before"
RunCore $d @('--quit') | Out-Null
Check 'taskbar' 'restored on quit' (Until { TaskbarVisible } 10)
# Hard kill (no clean shutdown), then the next start must restore it.
$p = StartCore $d
Until { -not (TaskbarVisible) } 15 | Out-Null
StopAll
# Same data folder (it holds the saved state), with the option now off.
Set-Content (Join-Path $d 'config.toml') "version = 1`n" -NoNewline
$p = StartCore $d
Check 'taskbar' 'restored on next start after a hard kill' (Until { TaskbarVisible } 15)
RunCore $d @('--quit') | Out-Null
StopAll
# Make sure the runner's taskbar is back regardless.
if (-not (TaskbarVisible)) { $p = StartCore $d; Start-Sleep 3; RunCore $d @('--quit') | Out-Null; StopAll }

# 6. Silent install and uninstall ---------------------------------------------
$inst = Join-Path ([IO.Path]::GetTempPath()) ("wimac-smoke-install-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
$key = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\WiMac'
$lnk = Join-Path ([Environment]::GetFolderPath('Programs')) 'WiMac.lnk'
$code = (Start-Process -FilePath (Join-Path $Bin 'wimac-setup.exe') -ArgumentList @('--silent', '--dir', "`"$inst`"") -PassThru -Wait).ExitCode
Check 'install' 'silent install exits 0' ($code -eq 0) "exit $code"
Check 'install' 'program files installed' ((Test-Path (Join-Path $inst 'wimac.exe')) -and (Test-Path (Join-Path $inst 'wimac-bar.exe')) -and (Test-Path (Join-Path $inst 'wimac-pomodoro.exe')))
Check 'install' 'Installed-apps entry written' (Test-Path $key)
Check 'install' 'Start-menu shortcut created' (Test-Path $lnk)
$code = (Start-Process -FilePath (Join-Path $inst 'wimac-setup.exe') -ArgumentList @('--uninstall', '--silent', '--dir', "`"$inst`"") -PassThru -Wait).ExitCode
Check 'install' 'silent uninstall starts (exit 0)' ($code -eq 0) "exit $code"
Check 'install' 'program folder removed' (Until { -not (Test-Path $inst) } 30)
Check 'install' 'Installed-apps entry removed' (Until { -not (Test-Path $key) } 30)
Check 'install' 'shortcut removed' (-not (Test-Path $lnk))

# 7. Modules ------------------------------------------------------------------
$pomo = (Join-Path $Bin 'wimac-pomodoro.exe').Replace("'", "''")
$d = NewData 'modules' "version = 1`n[[module]]`nid = `"pomodoro`"`npath = '$pomo'`nenabled = true`ncapabilities = [`"bar.item`", `"notice`"]`n"
$p = StartCore $d
Check 'modules' 'enabled module started' (Until { (Procs 'wimac-pomodoro').Count -eq 1 } 20)
$m = Procs 'wimac-pomodoro' | Select-Object -First 1
if ($m) { Stop-Process -Id $m.Id -Force }
Check 'modules' 'crashed module restarted' (Until { $n = Procs 'wimac-pomodoro'; $n.Count -eq 1 -and $n[0].Id -ne $m.Id } 20)
RunCore $d @('--quit') | Out-Null
Check 'modules' 'module stops with WiMac' (Until { (Procs 'wimac-pomodoro').Count -eq 0 } 15)
StopAll
$d = NewData 'nomodules' "version = 1`n[[module]]`nid = `"pomodoro`"`npath = '$pomo'`nenabled = false`n"
$p = StartCore $d
Start-Sleep -Seconds 5
Check 'modules' 'disabled module not started' ((Procs 'wimac-pomodoro').Count -eq 0)
RunCore $d @('--quit') | Out-Null
StopAll

# 8. Every UI demo scene stays up --------------------------------------------
$scenes = @(
    @{ n = 'island'; a = @(); e = @{ WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'island-expanded'; a = @(); e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_ISLAND_EXPANDED = '1' } },
    @{ n = 'notification'; a = @(); e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_ISLAND_NOTIF = '1' } },
    @{ n = 'volume-hud'; a = @(); e = @{ WIMAC_ISLAND_HUD = '1' } },
    @{ n = 'privacy-dots'; a = @(); e = @{ WIMAC_PRIVACY_DEMO = '1' } },
    @{ n = 'privacy-dots-with-media'; a = @(); e = @{ WIMAC_PRIVACY_DEMO = '1'; WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'control'; a = @('--open-panel', 'control'); e = @{} },
    @{ n = 'wifi-list'; a = @('--open-panel', 'wifi'); e = @{} },
    @{ n = 'bluetooth-list'; a = @('--open-panel', 'bluetooth'); e = @{} },
    @{ n = 'volume'; a = @('--open-panel', 'volume'); e = @{} },
    @{ n = 'output-devices'; a = @('--open-panel', 'output'); e = @{} },
    @{ n = 'today'; a = @('--open-panel', 'today'); e = @{} },
    @{ n = 'settings'; a = @(); e = @{ WIMAC_OPEN_SETTINGS = '1' } },
    @{ n = 'launcher'; a = @(); e = @{ WIMAC_LAUNCHER_QUERY = 'no' } },
    @{ n = 'dock-menu'; a = @(); e = @{ WIMAC_DOCK_MENU = '0' } },
    @{ n = 'missing-app'; a = @(); e = @{ WIMAC_TEST_LAUNCH = 'C:\nope\missing.exe' } }
)
foreach ($s in $scenes) {
    $d = NewData ("scene-" + $s.n)
    foreach ($k in $s.e.Keys) { Set-Item "Env:$k" $s.e[$k] }
    $p = Start-Process -FilePath $barExe -ArgumentList (@('--data-dir', "`"$d`"", '--exit-after-secs', '30') + $s.a) -PassThru
    Start-Sleep -Seconds 6
    $p.Refresh()
    Check 'scenes' "$($s.n) runs without crashing" (-not $p.HasExited) $(if ($p.HasExited) { "exit $($p.ExitCode)" } else { '' })
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    foreach ($k in $s.e.Keys) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 500
}

# 9. Idle soak ----------------------------------------------------------------
$d = NewData 'soak'
$env:WIMAC_ISLAND_DEMO = '1'
$p = StartCore $d
Remove-Item Env:WIMAC_ISLAND_DEMO
Until { (Procs 'wimac-bar').Count -eq 1 } 15 | Out-Null
Start-Sleep -Seconds 15
$bar = Procs 'wimac-bar' | Select-Object -First 1
$cpu0 = $bar.TotalProcessorTime.TotalMilliseconds
Start-Sleep -Seconds 30
$bar.Refresh()
$alive = -not $bar.HasExited
$cpu = if ($alive) { ($bar.TotalProcessorTime.TotalMilliseconds - $cpu0) / 300 } else { -1 }
$mem = if ($alive) { [math]::Round($bar.WorkingSet64 / 1MB) } else { -1 }
Check 'soak' 'bar alive after 45 s' $alive
Check 'soak' 'idle CPU under 3% of a core' ($alive -and $cpu -lt 3) ("{0:N2}%" -f $cpu)
Check 'soak' 'working set under 300 MB' ($alive -and $mem -lt 300) "$mem MB"
RunCore $d @('--quit') | Out-Null
StopAll

# Summary ---------------------------------------------------------------------
$failed = @($results | Where-Object { -not $_.Ok })
$lines = @('## WiMac smoke tests', '', "**$($results.Count - $failed.Count) / $($results.Count) checks passed**", '', '| Test | Check | Result | Detail |', '|---|---|---|---|')
foreach ($r in $results) { $lines += "| $($r.Test) | $($r.Check) | $(if ($r.Ok) { 'pass' } else { '**FAIL**' }) | $($r.Detail) |" }
if ($env:GITHUB_STEP_SUMMARY) { $lines -join "`n" | Out-File -Append -Encoding utf8 $env:GITHUB_STEP_SUMMARY }
Write-Host ("{0} of {1} checks passed" -f ($results.Count - $failed.Count), $results.Count)
if ($failed.Count -gt 0) { exit 1 }
