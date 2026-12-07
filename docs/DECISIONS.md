# WiMac Architecture Decision Records

Keep a short record of important decisions. Add a new dated section rather than silently rewriting history.

## ADR-001: Companion layer before shell replacement
**Status:** Accepted

**Decision:** MVP runs alongside Explorer and the Windows taskbar.

**Reason:** This reduces recovery risk, improves compatibility, and lets users exit WiMac without losing access to the normal desktop.

**Revisit when:** The companion layer is stable and a separate shell-integration proposal includes rollback and recovery testing.

## ADR-002: Rust core with narrow native bridge
**Status:** Accepted

**Decision:** Rust owns orchestration and application logic. C/C++ is limited to Windows integration that has a clear technical need.

**Reason:** Strong memory-safety defaults and a clear boundary around platform-specific code.

## ADR-003: No Electron in the core experience
**Status:** Accepted

**Decision:** Do not use Electron or a browser runtime for the always-running desktop core.

**Reason:** Runtime footprint and background resource use are central product constraints. A future exception requires a measured justification.

## ADR-004: Rendering technology remains proof-of-concept driven
**Status:** Superseded by ADR-007 (2026-11-09)

**Decision:** Compare DirectComposition, Direct2D, and WinUI 3 with a small prototype before selecting the primary rendering approach.

**Reason:** The best choice depends on component requirements, accessibility, animation, DPI behavior, and maintenance cost.

## ADR-005: Pinned stable Rust toolchain and MSVC target
**Status:** Accepted (2026-11-09)

**Decision:** Pin the toolchain with `rust-toolchain.toml` (stable 1.98.1, `x86_64-pc-windows-msvc`, rustfmt and clippy). Use edition 2024. CI runs fmt, clippy `-D warnings` and tests on `windows-latest`. Workspace lints deny undocumented `unsafe` blocks.

**Reason:** Reproducible builds locally and in CI. Toolchain upgrades become explicit, reviewable commits.

## ADR-006: No C++ bridge until a concrete need exists
**Status:** Accepted (2026-11-09)

**Decision:** Do not create `native/win32-bridge` yet. Display enumeration, DPI, DirectComposition, Direct2D, DirectWrite, DWM and UI Automation all work from Rust through `windows-rs` 0.62.

**Reason:** ADR-002 limits C++ to cases with a clear technical need. M0 found none. A C++ toolchain is available (MSVC 14.44, SDK 26100), but clang-format is not installed yet.

**Revisit when:** An API is missing from or impractical in `windows-rs`, or an existing C++ library offers a clear advantage.

## ADR-007: Win32 + DirectComposition + Direct2D for always-on surfaces
**Status:** Accepted (2026-11-09)

**Decision:**
- **Bar, dock and launcher:** Win32 windows (`WS_EX_NOREDIRECTIONBITMAP`), DirectComposition visuals and Direct2D/DirectWrite content, written in Rust. Translucency uses the DWM system backdrop.
- **Accessibility:** WiMac implements UI Automation providers itself.
- **Settings app:** the technology is decided separately before M5. WinUI 3 remains the leading candidate.

**Reason:** Measured in `docs/M0_VALIDATION_REPORT.md` §6:
- Startup to first frame is about 3–4× faster than a WinUI 3 window with the same content.
- Idle CPU is effectively zero.
- Idle CPU is about 15× lower (0.010% vs 0.156% of one core), private bytes are less than half (31.6 MB vs 72.5 MB), and the peak working set is much lower (47 MB vs 137 MB).
- There is no runtime to deploy (191 KB exe versus 215 MB).
- A minimal UIA provider worked with about 80 lines of code, so the accessibility cost is real but manageable.

**Costs:**
- Controls, layout and UIA trees are built by hand.
- Device-lost handling must be written by WiMac.
- Multi-monitor and mixed-DPI behaviour is still unverified on real hardware.

**Revisit when:** UIA or text-input requirements (for example launcher search) grow beyond what hand-built controls can reasonably support.

## ADR-008: Status items are WiMac indicators; the system tray stays in the taskbar
**Status:** Accepted (2026-11-09)

**Decision:** The top bar shows WiMac's own volume, network and battery indicators. They are driven by Core Audio endpoint callbacks, network connectivity-hint notifications and `WM_POWERBROADCAST`, so nothing is polled. Clicking them opens Windows Quick Settings (`ms-actioncenter:controlcenter`), and clicking the clock opens the notification centre (`ms-actioncenter:`). Third-party notification-area (tray) icons are **not** moved into the bar.

**Reason:** Tray icons are registered with whichever process owns `Shell_TrayWnd` (Explorer's taskbar). Hosting them means replacing or impersonating the shell tray, which ADR-001 and the product guardrails exclude from the MVP. Opening the native flyouts gives users the full set of Windows controls without duplicating privileged settings (PRODUCT_SPEC §4 "Not in MVP").

**Revisit when:** A shell-integration proposal (M6) with recovery testing exists.

## ADR-009: WiMac Control Center instead of moving the Windows taskbar or Quick Settings
**Status:** Accepted (2026-11-09)

**Decision:** We do not move the Windows taskbar, tray or Quick Settings to the top of the screen. WiMac provides its own compact Control Center under the bar instead:
- Wi-Fi and Bluetooth toggles through `Windows.Devices.Radios`.
- The connected network name through `NetworkInformation`.
- Volume through Core Audio.
- Battery level.
- A link to Windows Settings.

**Reason:** Windows 11 has no supported way to put the taskbar at the top. The known registry workaround is unsupported, is partly broken on current builds, and changes taskbar settings, which CLAUDE.md forbids. Windows also always positions Quick Settings relative to the taskbar.

**Revisit when:** Windows offers a supported taskbar position setting.

## ADR-010: Volume mixer uses documented Core Audio; device switching goes through Windows
**Status:** Accepted (2026-11-09)

**Decision:** The volume panel shows the default output and input device names, the master volume, microphone level and mute, and per-app volume and mute. These use documented Core Audio interfaces: `IMMDeviceEnumerator`, `IAudioEndpointVolume`, `IAudioSessionManager2` and `ISimpleAudioVolume`. App names come from each executable's `FileDescription`, as in Windows' own mixer. Changing the **default** device opens Windows Sound settings.

**Reason:** Windows has no public API for setting the default audio endpoint or for per-app output routing. Tools that do it rely on the undocumented `IPolicyConfig` / `IAudioPolicyConfig` COM interfaces. ENGINEERING_RULES prefers documented, supported APIs.

**Revisit when:** The user explicitly accepts the risk of undocumented interfaces (they can break in Windows updates). Any such use must be isolated in `wimac-platform` behind a feature flag, with a fallback to Settings.

## ADR-011: Switch the default audio device through the undocumented IPolicyConfig
**Status:** Accepted (2026-11-09), at the user's request. Partly supersedes ADR-010.

**Decision:** The volume panel lists the active output and input devices inside the panel (documented `EnumAudioEndpoints`). Picking one makes it the default for every role through `IPolicyConfig::SetDefaultEndpoint`. This is the undocumented COM interface Windows' own Sound settings use, and EarTrumpet and SoundSwitch use it too.

**Constraints:**
- The interface lives only in `apps/wimac-bar/src/policy.rs`.
- Any failure, such as a Windows update changing the interface, falls back to opening Windows Sound settings, so the user can always switch devices.
- No injection, registry writes or persistent state.

**Risk:** Microsoft may change or remove `IPolicyConfig` without notice. Switching must be re-tested on each Windows feature update.

**Revisit when:** Windows ships a public API for selecting the default endpoint.

## ADR-012: Bar and dock share one UI process
**Status:** Accepted (2026-11-10)

**Decision:** The dock runs inside `wimac-bar.exe`, next to the bar and its panels, instead of in a separate process.

**Reason:** They share one D3D/D2D device, one DirectComposition device, one glass compositor and one icon loader. A second process would roughly double the measured ~45 MB baseline (M0 report §6) for no user benefit. The core already supervises and restarts this process (PR #23), so a dock crash recovers the same way a bar crash does.

**Cost:** A crash in the dock also restarts the bar, and the other way round.

**Revisit when:** Either module has crash-rate data that justifies isolating it, or a module needs a different integrity level.

## ADR-013: Settings uses WiMac's own Fluent toolkit, not WinUI 3
**Status:** Accepted (2026-11-21). Resolves the "Settings app" question left open in ADR-007.

**Decision:** WiMac Settings is a window drawn with WiMac's existing toolkit (DirectComposition, Direct2D/DirectWrite, the glass backdrop, keyboard focus and UIA names). It runs inside the `wimac-bar` UI process. Changes are saved atomically to `config.toml` and applied immediately by rebuilding the bar, dock and island. You open it with Win+Alt+, or by clicking "WiMac" in the bar.

**Reason:**
- WinUI 3 measured a 215 MB self-contained runtime, more memory and slower startup (M0 report §6), and would add C# or C++ to a Rust codebase.
- The toolkit built for the bar and panels already covers segmented choices, switches, buttons, focus rings and screen-reader names.
- Settings now matches the rest of WiMac and adds no runtime.

**Cost:**
- Text input controls (for example editing pinned paths) would need to be built. For now the "Configuration file → Open" button covers advanced edits.
- No high-contrast theme yet.

**Revisit when:** Settings needs rich text entry, lists or complex layouts beyond what the toolkit reasonably supports.

## ADR-014: Brand wordmark

**Date:** 2026-12-07. **Status:** accepted.

The owner supplied the WiMac wordmark: a pixel "Wi" and a bold "Mać" (`docs/assets/brand/`). The first version placed a leaf over the "ć" that read as Apple's logo. That conflicted with the rule against Apple branding and carried trademark risk for a public release. The owner replaced the leaf with an original flourish before launch. The README, setup and terms keep a "not affiliated with Apple or Microsoft" statement. Any future mark must not resemble Apple or Microsoft logos.

## ADR-015: Opt-in hiding of the Windows taskbar

**Date:** 2026-12-07. **Status:** accepted.

**Context.** Users want the dock to be the only bottom bar. The product guardrails require the taskbar to stay available by default, and require any shell change to be opt-in, reversible, documented and recoverable.

**Decision.** Settings > Dock > "Hide the Windows taskbar" (`general.hide_taskbar`) is off by default. When it's on, the bar (`wimac_platform::win::taskbar::TaskbarHider`) does three things:
1. Saves the taskbar's current auto-hide state to `%LOCALAPPDATA%\WiMac\taskbar-state`.
2. Turns auto-hide on, which releases the screen space.
3. Hides `Shell_TrayWnd` and `Shell_SecondaryTrayWnd`, and hides them again from an out-of-context show-event hook (no polling, no injection).

Explorer itself is not stopped or replaced. The Win key, Start menu, Alt+Tab and notifications keep working.

**Recovery.** `taskbar::restore` shows the taskbar and puts the saved auto-hide state back. It's idempotent and runs:
- when the option is turned off;
- when the bar exits;
- when the core starts (this covers safe mode and recovery after a crash);
- whenever the bar process exits or crashes;
- when WiMac quits.

If WiMac can't run at all, the auto-hide setting is the only lasting change. Undo it in Windows Settings > Personalization > Taskbar > Taskbar behaviors.

## ADR-016: Module contract (out-of-process plugins)

**Date:** 2026-12-07. **Status:** accepted, implemented (see the amendment below).

**Context.** M6 calls for a plugin/module contract, so widgets and third-party additions can extend WiMac. The product rules require optional modules to fail independently, the core to stay responsive when a module crashes, IPC restricted to the current user, and validated input.

**Decision.**
1. **Out of process only.** A module is its own executable, started and supervised by the core like `wimac-bar` (the existing `RestartPolicy`, with backoff). In-process DLL plugins are rejected: a crash or hang in third-party code would take down the bar, and loading foreign DLLs into a shell-adjacent process is a security risk.
2. **Transport.** One named pipe per module, `\.\pipe\WiMac.<instance>.module.<id>`, created by the core:
   - The security descriptor grants the current user only. `PIPE_REJECT_REMOTE_CLIENTS` is set.
   - The core checks the client's process ID against the child it started.
3. **Framing.** A 4-byte little-endian length followed by UTF-8 JSON. Frames are limited to 64 KiB, and each module to 100 messages per second; frames over the limit are dropped and logged.
4. **Messages** (versioned, each with `id` and `type`; unknown fields are ignored, and unknown types get an `error` reply):
   - Module to core:
     - `hello {contract: 1, name, version, capabilities[]}`
     - `item.set {slot: "bar"|"panel", key, text, icon?, tooltip?}`
     - `item.remove {key}`
     - `notice {text}`
   - Core to module:
     - `welcome {contract, granted[]}`
     - `click {key}`
     - `theme {dark, accent}`
     - `shutdown {}`
   - Either side: `error {for_id, message}`.
5. **Capabilities.** A module only gets what it declares and the user approves in Settings, for example `bar.item`, `panel.widget` or `notice`. A `network` capability is shown to the user, since WiMac itself makes no network connections (PRIVACY.md).
6. **Configuration.** Modules are listed as `[[module]] id, path, enabled` in `config.toml`. All are disabled by default. Safe mode starts none of them.
7. **Lifecycle.** A module gets `shutdown` and 3 s to exit before it's terminated. After repeated crashes it's disabled until the next start, with a notice.
8. **Crate.** A new `crates/wimac-ipc` holds the frame codec, message types and validation as pure, fuzz-tested code, shared by the core and a small `wimac-module` SDK crate for module authors.

**Consequences.**
- Rendering stays in WiMac: modules supply text and icons, not pixels. That keeps the look consistent and avoids GPU surfaces per module.
- Richer widgets would need a later version of the contract.

**Not decided yet:** how modules are discovered or distributed (signing, an install folder), so nothing auto-loads.

**ADR-016 amendment (2026-12-07, implemented).** The **bar** hosts modules, not the core: the bar draws their items and receives the clicks, so routing through the core would add an IPC hop and a process for no isolation gain. The core still supervises the bar, and the bar supervises its modules with the same backoff idea (1 s, 5 s, 30 s, then off with a notice). Implemented in `crates/wimac-ipc` (protocol and secure pipe), `crates/wimac-module` (SDK), `apps/wimac-bar/src/module_host.rs` and the sample `modules/wimac-pomodoro`. Status: **accepted**. Capability grants live in `config.toml` for now; a Settings page for them comes later.
