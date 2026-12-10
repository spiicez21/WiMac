<#
.SYNOPSIS
  Render WiMac product screenshots on a clean machine (CI), never on a
  personal desktop: sets an on-brand wallpaper, runs wimac-bar in each demo
  state against a throwaway data folder, and saves full-screen PNGs.

.DESCRIPTION
  Meant for the GitHub Actions Windows runner (.github/workflows/shots.yml).
  It changes that machine's wallpaper and display resolution, so don't run
  it on your own PC unless you want that. Every process it starts is stopped
  by its PID.
#>
param(
    [string]$Bin = "target/release",
    [string]$Out = "shots",
    [int]$Settle = 6
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
New-Item -ItemType Directory -Force $Out | Out-Null

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Native {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int SystemParametersInfo(int a, int b, string c, int d);
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct DEVMODE {
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
    public short dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra;
    public int dmFields, dmPositionX, dmPositionY, dmDisplayOrientation, dmDisplayFixedOutput;
    public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
    public short dmLogPixels;
    public int dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency;
    public int dmICMMethod, dmICMIntent, dmMediaType, dmDitherType, dmReserved1, dmReserved2, dmPanningWidth, dmPanningHeight;
  }
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern bool EnumDisplaySettings(string d, int m, ref DEVMODE dm);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern int ChangeDisplaySettings(ref DEVMODE dm, int f);
}
"@
[Native]::SetProcessDPIAware() | Out-Null

# 1920x1080 if the virtual display allows it (best effort).
$dm = New-Object Native+DEVMODE
$dm.dmSize = [Runtime.InteropServices.Marshal]::SizeOf($dm)
if ([Native]::EnumDisplaySettings($null, -1, [ref]$dm)) {
    $dm.dmPelsWidth = 1920; $dm.dmPelsHeight = 1080; $dm.dmFields = 0x180000
    $r = [Native]::ChangeDisplaySettings([ref]$dm, 0)
    Write-Host "display change result: $r"
}

# Windows Server has its own cmdlet for this (best effort).
try { Set-DisplayResolution -Width 1920 -Height 1080 -Force -ErrorAction Stop } catch { Write-Host "Set-DisplayResolution: $_" }

# Wallpaper (SPI_SETDESKWALLPAPER = 20, update + broadcast = 3); Server may
# ignore it, so a borderless full-screen backdrop window shows it as well.
$wall = (Resolve-Path (Join-Path $root 'scripts/shots/wallpaper.jpg')).Path
[Native]::SystemParametersInfo(20, 0, $wall, 3) | Out-Null
(New-Object -ComObject Shell.Application).MinimizeAll()
Start-Sleep -Seconds 1
$backdrop = New-Object System.Windows.Forms.Form
$backdrop.FormBorderStyle = 'None'
$backdrop.StartPosition = 'Manual'
$backdrop.Bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$backdrop.BackgroundImage = [System.Drawing.Image]::FromFile($wall)
$backdrop.BackgroundImageLayout = 'Zoom'
$backdrop.BackColor = [System.Drawing.Color]::FromArgb(10, 18, 34)
$backdrop.ShowInTaskbar = $false
$backdrop.Show()
function Wait([double]$s) {
    $until = (Get-Date).AddSeconds($s)
    while ((Get-Date) -lt $until) { [System.Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 50 }
}
Wait 1

function Capture([string]$name) {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $path = Join-Path $Out ($name + '.png')
    $bmp.Save($path)
    $g.Dispose(); $bmp.Dispose()
    Write-Host ("captured {0} ({1}x{2})" -f $name, $b.Width, $b.Height)
}

# name, extra arguments, environment variables
$scenes = @(
    @{ n = 'desktop';         a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'notch-expanded';  a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_ISLAND_EXPANDED = '1' } },
    @{ n = 'notch-notif';     a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_ISLAND_NOTIF = '1' } },
    @{ n = 'volume-hud';      a = @();                         e = @{ WIMAC_ISLAND_HUD = '1' } },
    @{ n = 'privacy';         a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_PRIVACY_DEMO = '1' } },
    @{ n = 'control-center';  a = @('--open-panel', 'control'); e = @{ WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'volume';          a = @('--open-panel', 'volume');  e = @{ WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'today';           a = @('--open-panel', 'today');   e = @{ WIMAC_ISLAND_DEMO = '1' } },
    @{ n = 'settings';        a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_OPEN_SETTINGS = '1' } },
    @{ n = 'launcher';        a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_LAUNCHER_QUERY = 'no' } },
    @{ n = 'dock-hover';      a = @();                         e = @{ WIMAC_ISLAND_DEMO = '1'; WIMAC_DOCK_HOVER = '1' } }
)

$bar = Join-Path $Bin 'wimac-bar.exe'
foreach ($s in $scenes) {
    $data = Join-Path ([IO.Path]::GetTempPath()) ("wimac-shot-" + $s.n)
    New-Item -ItemType Directory -Force $data | Out-Null
    # Pin a few standard apps so the dock has content on a bare machine.
    Set-Content (Join-Path $data 'config.toml') @"
version = 1
[general]
hide_taskbar = true
[appearance]
theme = "dark"
[dock]
customized = true
pinned = ['C:\Windows\explorer.exe', 'C:\Windows\System32\notepad.exe', 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe', 'C:\Windows\System32\cmd.exe', 'C:\Windows\System32\mspaint.exe']
"@
    foreach ($k in $s.e.Keys) { Set-Item "Env:$k" $s.e[$k] }
    $env:WIMAC_ISLAND_DEMO_ART = (Resolve-Path (Join-Path $root 'scripts/shots/cover.png')).Path
    $args = @('--data-dir', "`"$data`"", '--exit-after-secs', '60') + $s.a
    $p = Start-Process -FilePath $bar -ArgumentList $args -PassThru
    Wait $Settle
    Capture $s.n
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    foreach ($k in $s.e.Keys) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
    Wait 1
}

# The setup window (no install happens unless its buttons are clicked).
$setupDir = Join-Path ([IO.Path]::GetTempPath()) 'wimac-shot-setup'
$p = Start-Process -FilePath (Join-Path $Bin 'wimac-setup.exe') -ArgumentList @('--dir', "`"$setupDir`"") -PassThru
Wait 4
Capture 'setup'
Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
