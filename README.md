<p align="center"><img src="docs/assets/banner.png" alt="WiMac: a Mac OS layer for Windows desktop. Beta version, made in Rust" width="100%"></p>

# WiMac

**A macOS-inspired desktop layer for Windows 11: a menu bar, dock, launcher, media island and window tools, built natively in Rust.**

> **Public beta (1.x).** Expect bugs. WiMac runs *alongside* Explorer and the Windows taskbar and never replaces them. You can always get back to the normal desktop.

## Features

- **Menu bar:** frosted glass, the active app, and status icons. Control Center has Wi-Fi, Bluetooth, hotspot and cast. The volume mixer has per-app volume and lets you switch devices from the panel.
- **Dock:** pinned and running apps (including Store apps), animations, a right-click menu, and smart auto-hide.
- **Launcher:** app search with **Win+Alt+Space**.
- **Media island:** now playing with artwork, progress and controls, plus incoming notifications.
- **Window tools:** snap to halves and quarters, centre, move between displays, minimise and restore, and cycle an app's windows.
- **WiMac Settings:** theme, accent colour, transparency and motion, plus dock and island options (**Win+Alt+,**).
- **Lightweight:** native Win32, Direct2D and DirectComposition, with no browser runtime. Idle CPU is about 0.4% of one core, measured with `scripts/perf-baseline.ps1`.

## Install

1. Download `WiMac-<version>-beta-x64.zip` from [Releases](https://github.com/spiicez21/WiMac/releases), and check it against the `.sha256` file.
2. Unzip it and run **`wimac-setup.exe`**.

Setup installs for your account only, with **no administrator rights**. It doesn't change your shell, sign-in or taskbar settings. Starting at sign-in is opt-in. Uninstall from **Settings > Apps > Installed apps**. [docs/INSTALL.md](docs/INSTALL.md) lists exactly what is written and removed.

**Requirements:** Windows 11 (x64). Windows 10 may work, but it isn't supported.

## Shortcuts

| Shortcut | Action |
|---|---|
| Win+Alt+Space | Launcher |
| Win+Alt+, | WiMac Settings |
| Win+Alt+C / V | Control Center / Volume |
| Win+Alt+← → ↑ ↓ | Snap left, right, maximise, centre |
| Win+Alt+1 … 4 | Quarters |
| Win+Alt+N | Move to the next display |
| Win+Alt+M / R | Minimise / restore |
| Win+Alt+` | Next window of the same app |

## If something goes wrong

- Quit: `wimac.exe --quit`, or end it in Task Manager. Explorer and the taskbar keep working either way.
- Safe mode: `wimac.exe --safe-mode` starts WiMac with default settings.
- Report a bug: [open an issue](https://github.com/spiicez21/WiMac/issues/new/choose). WiMac Settings > About > Export creates a diagnostics folder you can attach after reviewing it.

## Privacy

WiMac has no telemetry and no accounts, and makes no network connections of its own. Everything stays on your PC. See [legal/PRIVACY.md](legal/PRIVACY.md).

## Build from source

Requirements:
- Rust (the version is pinned in `rust-toolchain.toml`)
- Visual Studio Build Tools with the C++ workload and the Windows 11 SDK

```powershell
cargo test --workspace
powershell -ExecutionPolicy Bypass -File scripts/package.ps1   # dist\WiMac-<version>\
```

The architecture and engineering rules are in [docs/](docs/). Start with `ARCHITECTURE.md` and `ENGINEERING_RULES.md`.

## AI usage disclosure

WiMac's code, tests and documentation were written with AI assistance: [Claude Code](https://claude.com/claude-code) (Anthropic). The maintainer directed the work, reviewed changes and tested on real hardware. AI-written code goes through the same checks as any other code: formatting, clippy with warnings as errors, tests, and CI on every pull request.

**Not AI-generated:** the WiMac logo, wordmark and README banner (`docs/assets/`) were made by the maintainer.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. Use of the beta is also covered by the [terms of use](legal/TERMS.md).

WiMac is an independent project. It is not affiliated with, endorsed by or sponsored by Apple Inc. or Microsoft Corporation. macOS and Windows are trademarks of their respective owners.
