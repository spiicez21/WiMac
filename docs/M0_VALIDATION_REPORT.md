# M0 Technical Validation Report

**Date:** 2026-11-09 · **Milestone:** M0 – Repository and technical validation · **Status:** Validation done; implementation not started.

## 1. Repository state

- The repository held only planning material: `CLAUDE.md`, `README.md`, `docs/*`, `.claude/` (agents, `/plan`, `/verify`, deny-list settings).
- It was not a git repository. It now has `main` (the planning baseline) and the branch `m0/technical-validation` (this report).
- There is no Rust or C++ code yet.

## 2. Development environment

| Item | Found | Status |
|---|---|---|
| OS | Windows 11 Home, build 10.0.26200.9711, x64 | OK (baseline) |
| Displays | 1 monitor, effective DPI 120 (125%) | **Gap:** multi-monitor and mixed-DPI tests need a second display |
| Git / GitHub CLI | git 2.55.0, gh 2.100.0 | OK |
| Rust | rustup 1.29.1, stable `1.98.1` `x86_64-pc-windows-msvc`, with clippy and rustfmt | OK |
| MSVC | VS 2022 Build Tools, MSVC 14.44.35207 | OK. It is not on PATH by default, so builds use `vcvars64.bat` |
| Windows SDK | 10.0.26100.0 (plus older SDKs) | OK. It includes `d2d1.h`, `dcomp.h`, `dwmapi.h` and the UIA headers |
| CMake / Ninja | 4.4.4 / 1.13.2 | OK |
| clang-format / clang | Not installed | **Gap:** no C++ formatter. Needed only if C++ is added |
| Python | 3.12.10 | OK (scripts and tooling only) |
| Windows App SDK runtime | Not checked (the query was blocked by a permission prompt) | Check before any WinUI 3 spike |

### Toolchain smoke tests (run in a scratch directory, not in the repo)

1. **C++:** `cl /W4 /WX /std:c++20` compiled a program that links `user32`, `d2d1` and `dcomp`. The program called `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` and got `1`, and `D2D1CreateFactory` returned `S_OK`. **Pass.**
2. **Rust:** `windows` crate 0.62.2 with the `Win32_Graphics_Gdi`, `Win32_UI_HiDpi` and `Win32_Graphics_Direct2D` features. The program set per-monitor-v2 awareness and listed the monitor with `EnumDisplayMonitors` + `GetDpiForMonitor`, which printed `dpi=120`. **Pass.**
   - API note: in windows 0.62, `BOOL` has moved to `windows::core::BOOL`.

## 3. Rendering options research

The candidates are compared for always-on, lightweight surfaces: the top bar, dock and launcher.

| Criterion | Win32 + DirectComposition + Direct2D/DirectWrite | Win32 + Windows.UI.Composition (visual layer interop) | WinUI 3 (Windows App SDK) |
|---|---|---|---|
| Rust access | Full, through `windows-rs` | Full, through `windows-rs` WinRT projections + `ICompositorDesktopInterop` | No official Rust XAML authoring. Realistically needs C++/WinRT or C# |
| Runtime dependency | None (inbox OS components) | None (inbox) | Windows App SDK runtime (framework package or self-contained, which adds MBs) |
| Expected footprint | Lowest. One swap chain or surface per window | Low | Highest: XAML framework per process. **Must be measured** |
| Animation | DComp animations run on the compositor thread, so the UI thread is idle | Implicit and keyframe animations, expression animations | Rich, built in |
| Blur/translucency | Use the DWM system backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`, Win11 22H2+), with no custom blur | Backdrop brushes plus DWM backdrop | Mica/Acrylic controllers built in |
| DPI | Manual: PMv2 + `WM_DPICHANGED`. Direct2D/DirectWrite scale cleanly | Manual (same as DComp) | Mostly automatic |
| Accessibility | **Manual UI Automation provider** (`IRawElementProviderSimple`/`Fragment`). This is the largest cost | Manual UIA (same) | Built in |
| Controls (text input, lists) | Hand-built | Hand-built | Built in. Best fit for a Settings UI |
| Maintenance risk | Stable, long-lived APIs | Stable. Interop is documented for Win32 apps | Fast-moving SDK, versioning and deployment overhead |

### Recommendation (proposed; to be confirmed by the M0 proof of concept)

- **Bar, dock, launcher:** Win32 top-level windows with `WS_EX_NOREDIRECTIONBITMAP`, DirectComposition visuals, and Direct2D/DirectWrite content, all in Rust via `windows-rs`. Translucency comes from the DWM system backdrop rather than custom blur. Windows.UI.Composition stays an option if DComp animation turns out too limited.
- **Settings app:** postpone the decision. WinUI 3 (C++/WinRT or C#) is the leading candidate because of its controls and accessibility. It is a separate, non-always-running process, so its footprint matters less. It needs its own ADR before M5.
- **C++ bridge:** **none for now.** Every API used so far works through `windows-rs`. Following ADR-002, add `native/win32-bridge` only when a concrete need appears.
- **Main risk:** accessibility. A custom-drawn surface needs its own UIA provider. The PoC must include a minimal UIA provider (one button with a name and invoke) to size this work before the stack is locked in.

## 4. M0 implementation plan

Each step is a separate branch and PR into `main`, with small conventional commits.

| # | Branch | Scope | Acceptance criteria |
|---|---|---|---|
| 1 | `m0/workspace-ci` | Root `Cargo.toml` workspace, `rust-toolchain.toml` (stable, pinned to 1.98), `.gitignore`, `rustfmt.toml`, GitHub Actions on `windows-latest` running fmt, clippy `-D warnings` and test | `cargo fmt --check`, clippy and test all pass locally and in CI |
| 2 | `m0/display-topology` | `crates/wimac-platform`: a `DisplayInfo` model plus `enumerate_displays()` (monitor rect, work area, effective DPI, scale, primary) behind a small trait, with documented `unsafe` | Unit tests for scale math and the model. An integration test asserts at least 1 display with DPI ≥ 96 |
| 3 | `m0/render-poc` | `apps/poc-render` (throwaway, clearly labelled): a borderless top-strip window on every monitor using PMv2, DComp + D2D text (a clock), a DWM backdrop, handling for `WM_DPICHANGED` and `WM_DISPLAYCHANGE`, a minimal UIA provider, and Esc or close to quit. No startup registration and no shell changes | Crisp at 100–200% scaling. Redraws on DPI change. Idle CPU ≈ 0 with no timers except a 1/min clock tick aligned to the minute. Accessibility Insights sees the element |
| 4 | `m0/render-measure` | Measure the PoC with the TEST_PLAN method: working set, private bytes, idle CPU over 5 min, startup over 5 runs. Optional: a minimal WinUI 3 window for a footprint comparison (needs the Windows App SDK installed, with approval) | The numbers and the hardware they were measured on are recorded in this report |
| 5 | `m0/adrs` | Set ADR-004 to Accepted, or revise it, with the measured data. Add ADR-005 (toolchain and pinning) and ADR-006 (no C++ bridge until needed) | ROADMAP M0 boxes ticked |

**Exit check (from the ROADMAP):** clean build, repeatable test setup, documented rendering choice.

## 5. Open items needing the user

1. **Second monitor:** mixed-DPI and multi-monitor validation (ROADMAP M0) cannot be finished on this machine's single 125% display.
2. **GitHub remote:** none is configured. CI only runs once a remote exists. Should a private repo be created with `gh`?
3. **WinUI 3 comparison spike:** needs the Windows App SDK installed. Is that approved?
4. **clang-format:** install it (through the LLVM or VS "C++ Clang tools" component) only if C++ is introduced later.

## 6. Measurement results (step 4)

**Hardware:** Windows 11 Home 10.0.26200.9711, x64, 20 logical CPUs, one 2560×1600 display at 125%.

**Method (from TEST_PLAN):**
- Release builds, warm launches.
- Startup is time to first composed frame (PoC) or first `Activate` (WinUI), measured over 6 runs.
- Idle CPU is the change in `TotalProcessorTime` over 300 s, sampled 20 s after launch.
- Memory comes from `Get-Process` at the end of the idle window.
- Both apps show the same content: a "WiMac" label plus an HH:mm clock, with an acrylic backdrop and no title bar.

| Metric | Win32 + DComp + D2D (Rust, `apps/poc-render`) | WinUI 3 1.8 (C#, self-contained, `spikes/winui3-hello`) |
|---|---|---|
| Startup to first frame (6 runs) | 83–102 ms | 316–483 ms |
| Idle CPU over 5 min (% of one core) | 0.010% (31 ms CPU in 300 s) | 0.156% (469 ms CPU in 300 s) |
| Working set | 46.7 MB | 45.5 MB (peak 137.4 MB at startup; the PoC peak was 46.7 MB) |
| Private bytes | 31.6 MB | 72.5 MB |
| Threads / handles | 26 / 1112 | 55 / 1896 |
| Distributable size | 191 KB exe (inbox OS DLLs only) | 215 MB folder (.NET + Windows App SDK self-contained) |
| Accessibility | Manual UIA provider (about 80 lines). A UIA client sees `Name="WiMac bar, 15:19"` with type Pane | Built in |

**Notes:**
- Most of the PoC's memory and threads come from the D3D11 hardware device and the GPU driver, not from WiMac code.
- One shared device per process keeps that cost fixed no matter how many bars there are.
- Using a WARP or DComp-only path could reduce it further. That is a candidate M2 experiment.
- The C# figure includes the .NET runtime. A C++/WinRT WinUI app would be lighter, but it would still carry the XAML framework.
- **Not verified:** multi-monitor and mixed-DPI behaviour (only one display is available). The rebuild-on-change code path exists but has not been exercised with a real second display.
- **Not verified:** device-lost recovery is out of PoC scope and is needed in M2.
- **Visual check:** whether the backdrop looks right has not been checked by a person yet. `DwmSetWindowAttribute` succeeded.
