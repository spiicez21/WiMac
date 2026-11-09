# M1 Plan: Core lifecycle

**Goal:** a headless `wimac-core` process that starts, runs for a long time, and exits cleanly. It has structured logs, a versioned TOML config that recovers from corruption, a single running instance, and safe-mode and restart paths. There is no UI in M1 (ROADMAP exit: "core can run for a long session without UI modules and recover from invalid config").

## Slices (one branch and PR each)

| # | Branch | Scope | Acceptance |
|---|---|---|---|
| 1 | `m1/config` | `crates/wimac-config`: schema v1 (`version`, `general.safe_mode`, `appearance.theme`, `appearance.reduced_motion`, `log.level`), defaults, validation, `load_or_recover` (invalid file → timestamped `.bak` + defaults), atomic save (temp file + rename), migration hook | Unit tests cover: missing file, valid, unknown version, bad TOML, out-of-range values, backup creation, round trip |
| 2 | `m1/logging` | `crates/wimac-core` logging: `tracing` + a rolling file under `%LOCALAPPDATA%\WiMac\logs`, with level from config and env. No personal data | Log lines carry a timestamp, level and module. Files rotate daily and the newest 7 are kept |
| 3 | `m1/lifecycle` | `apps/wimac` binary: state machine `Starting → Running → Stopping → Stopped`, and a hidden message window for `WM_QUERYENDSESSION`/`WM_ENDSESSION`, Ctrl+C and the console close event, followed by clean shutdown | State-transition unit tests. Process exits 0 on every shutdown signal |
| 4 | `m1/single-instance` | Named mutex `Local\WiMac.Core.<user SID>`. A second launch signals the first to show itself or restart, then exits | Integration test: the second instance exits with a documented code |
| 5 | `m1/safe-mode` | `--safe-mode` flag or config value disables optional modules. `--restart` relaunches the process. Crash-loop guard: 3 crashes within 60 s switches to safe mode | Tests for the guard logic. Manual: kill -9 three times leads to safe mode |

## Dependencies (as ENGINEERING_RULES requires)

| Crate | Purpose | License | Footprint / notes |
|---|---|---|---|
| `serde` 1 (derive) | Config (de)serialization | MIT/Apache-2.0 | Compile-time cost only. The de facto standard |
| `toml` 1.2 | TOML parser (the ADR-selected format) | MIT/Apache-2.0 | Small and pure Rust. Maintained by the toml-rs team |
| `tracing` 0.1, `tracing-subscriber` 0.3, `tracing-appender` 0.2 | Structured logging, rolling files | MIT | `tracing-appender` uses one background writer thread. This is acceptable because it is not polling |

None of them need network access or unsafe code from WiMac. The Windows-native alternative (ETW) is noted for a later diagnostics feature.

## Risks

- `%LOCALAPPDATA%` comes from `SHGetKnownFolderPath(FOLDERID_LocalAppData)`, not from environment variables.
- Atomic replace on Windows uses `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`, which is what `std::fs::rename` does.
- No registry writes and no startup registration in M1. Autostart stays opt-in and arrives in a later milestone.
