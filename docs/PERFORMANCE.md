# WiMac performance measurements

Every number here gives its method and the hardware it was measured on (see TEST_PLAN, "Performance methodology"). The numbers are measurements, not guarantees.

**Hardware:** Windows 11 Home 10.0.26200, x64, 20 logical CPUs, one 2560×1600 display at 125%.

## Startup of `wimac-bar` (2026-11-20)

**Method:** release build, warm launch, 3 runs each, `WIMAC_PROFILE=1`, which prints the duration of each startup phase to stderr.

| Phase | Time | Notes |
|---|---|---|
| Config, instance guard, COM, status sources, radios, Wi-Fi, audio, icon loader | ~20 ms | |
| GPU devices (`gfx`: D3D11 → D2D → DComp) | 165–187 ms | Driver-bound, and the largest fixed cost |
| Bars built and first frame committed | 50–56 ms | |
| **Bar first frame** | **237–259 ms** | Before this change: 499–546 ms |
| Dock (deferred until after the first frame) | 229–272 ms | Dominated by loading 8 shell icons from their 256 px images |
| **Dock rebuild** (an app opens or closes) | **15–30 ms** | Before this change: ~250 ms, blocking the UI |

**Changes:**
- The dock is now built after the bar's first frame (`WM_APP_BUILD_DOCK`), so its icon loading no longer delays the bar.
- Shell icons are cached by path and size in `Icons`. Previously every dock rebuild reloaded every icon.

**Next candidates:**
- Load dock icons off the UI thread (extract pixels on a worker thread and create the bitmaps on the UI thread).
- Share the GPU device with the core if the core ever draws UI.

## Idle

- **Bar (M2):** 0 ms CPU over 10–20 s idle after warm-up (see `docs/M2_PLAN.md`).
- **Rendering PoC (M0):** 0.010% of one core over 5 minutes (see `docs/M0_VALIDATION_REPORT.md` §6).

## Regression baseline (M5)

`scripts/perf-baseline.ps1` measures `wimac-bar` against a throwaway data folder (your settings are untouched) and compares it with `perf/baseline.json`:

| Metric | How |
|---|---|
| `first_frame_ms` | Median of `-Runs` warm launches (`WIMAC_PROFILE=1`) |
| `dock_deferred_ms` | Median deferred dock build in the same launches |
| `idle_cpu_percent` | CPU time over `-IdleSeconds` after a `-Warmup`, as % of one core |
| `working_set_mb`, `private_mb` | Memory at the end of the idle window |

Each metric fails if it exceeds `max(baseline × (1 + tolerance), floor)`. The floor keeps tiny baselines (idle CPU) from flagging noise, and the 1% idle-CPU floor matches the CLAUDE.md target. Exit codes: 0 = pass, 1 = regression, 2 = measurement failed.

```powershell
pwsh scripts/perf-baseline.ps1            # check
pwsh scripts/perf-baseline.ps1 -Update    # record new baseline values after an intended change
```

It needs a GPU and an interactive desktop, so it runs locally before merging performance-sensitive changes, not in CI. A second bar appears on screen while it runs. Baseline recorded 2026-11-21 with music playing: first frame 490 ms, dock 175 ms, idle 0.44% of a core, working set 100 MB, private 82 MB. Do not touch the PC during the run (the idle window measures the "away" state).

### Findings while recording the baseline (2026-11-21, music playing)

| Change | Idle CPU (% of one core) |
|---|---|
| Before | 6.35 |
| Album art cached per track (was re-read on every playback event) | 3.83 |
| Notification re-read every 15 s instead of 3 s (each read ≈ 240 ms with 97 notifications) | 2.06 (15 s costs ≈ 1.6) |
| Adaptive re-read: every 15 s while the user is active, every 60 s after 60 s without input | **0.44** (away) |
| Dock and island off | 0.08 |

- Unpackaged apps get no `NotificationChanged` event. WiMac also re-reads when a window from the shell's notification host is shown or uncloaked, but on the development machine the toast pop-up raised neither event (checked with `WIMAC_TOAST_DEBUG=1`). For now, notifications reach the island within 15 s while you are at the PC, or within 60 s once there has been no input for a minute. Next candidate: package WiMac (sparse package) to get the real change event.
- **First frame:** median about 530 ms under the script, 354 ms in a direct launch. GPU device creation is 226 ms of that, against 165–187 ms on 2026-11-20 (GPU busy with video playback). This is still above the 2026-11-20 figure of 237–259 ms and is an open item.
