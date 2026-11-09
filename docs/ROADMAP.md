# WiMac Roadmap

Milestones are capability-based. Do not move forward just because a calendar date has arrived.

## M0 - Repository and technical validation
- [x] Create Rust workspace and CI.
- [x] Confirm Windows SDK/toolchain setup.
- [x] Build a minimal native window proof of concept.
- [~] Test per-monitor DPI and multi-monitor enumeration. (Single display at 125% verified. Multi-monitor and mixed-DPI need a second display.)
- [x] Compare DirectComposition, Direct2D, and WinUI 3 for the first UI surface.
- [x] Record decisions in ADRs (ADR-005 to ADR-007).

**Exit:** clean build, repeatable test setup, documented rendering choice.

## M1 - Core lifecycle
- [ ] Core process starts and exits cleanly.
- [ ] Structured logging.
- [ ] Versioned TOML config.
- [ ] Config validation and recovery backup.
- [ ] Single-instance coordination.
- [ ] Safe mode and restart mechanism.

**Exit:** core can run for a long session without UI modules and recover from invalid config.

## M2 - Top bar vertical slice
- [ ] Native top-level window.
- [ ] Display topology awareness.
- [ ] Per-monitor DPI handling.
- [ ] Clock/date component.
- [ ] Keyboard and accessibility basics.
- [ ] Theme and reduced-motion settings.

**Exit:** stable on one and two monitor setups, including mixed DPI.

## M3 - Dock and launcher
- [ ] Pinned app model.
- [ ] Running app indicators.
- [ ] Launch from Start Menu shortcuts.
- [ ] Search and keyboard navigation.
- [ ] Dock placement and auto-hide policy.
- [ ] App launch error reporting.

**Exit:** everyday app launching works without interfering with Windows taskbar.

## M4 - Window tools
- [ ] Enumerate eligible top-level windows.
- [ ] Focus/minimize/maximize/restore.
- [ ] Move windows between displays.
- [ ] Basic tiling presets.
- [ ] Graceful handling of protected/elevated windows.
- [ ] Tests for display disconnect and window destruction races.

**Exit:** window actions are reliable and limitations are documented.

## M5 - Settings and polish
- [ ] Settings UI.
- [ ] Light/dark themes.
- [ ] Accent and transparency controls.
- [ ] Notification integration investigation.
- [ ] Installer and uninstaller.
- [ ] Diagnostics export.
- [ ] Performance profiling and regression baseline.

**Exit:** usable MVP with documented install, update, uninstall, and recovery.

## M6 - Advanced desktop experience
- [ ] Workspace UI.
- [ ] Windows virtual desktop integration investigation.
- [ ] Plugin/module contract.
- [ ] Optional widgets.
- [ ] Deeper shell integration feasibility study.

**Exit:** feature proposals backed by compatibility, security, and recovery analysis.

## Release gates
- No unresolved data-loss or desktop-recovery issue.
- Installer and uninstaller tested on clean Windows 11.
- Multi-monitor and mixed-DPI checklist passes.
- Idle and startup performance measured and published.
- Crash recovery verified.
