<#
.SYNOPSIS
  Build a WiMac release folder and zip: dist\WiMac-<version>\ with wimac.exe,
  wimac-bar.exe and wimac-setup.exe. Run wimac-setup.exe from that folder
  to install. This script only builds; it installs nothing.
#>
param([switch]$NoBuild)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not $NoBuild) {
    $cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
    if (-not $cargo) { $cargo = Join-Path $HOME '.cargo/bin/cargo.exe' }
    & $cargo build --release --locked -p wimac -p wimac-bar -p wimac-setup -p wimac-pomodoro
    if ($LASTEXITCODE -ne 0) { throw 'build failed' }
}
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
$out = Join-Path $root "dist/WiMac-$version"
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($f in 'wimac.exe', 'wimac-bar.exe', 'wimac-setup.exe', 'wimac-pomodoro.exe') {
    Copy-Item (Join-Path $root "target/release/$f") $out -Force
}
$zip = "$out.zip"
Compress-Archive -Path "$out/*" -DestinationPath $zip -Force
Write-Host "packaged $out and $zip"
