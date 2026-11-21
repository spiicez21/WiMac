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
- [x] Core process starts and exits cleanly.
- [x] Structured logging.
- [x] Versioned TOML config.
- [x] Config validation and recovery backup.
- [x] Single-instance coordination.
- [x] Safe mode and restart mechanism.

**Exit:** core can run for a long session without UI modules and recover from invalid config.

## M2 - Top bar vertical slice
- [x] Native top-level window.
- [x] Display topology awareness.
- [~] Per-monitor DPI handling. (Verified at 125% on one display. Mixed DPI needs a second monitor.)
- [x] Clock/date component.
- [x] Keyboard and accessibility basics.
- [x] Theme and reduced-motion settings.

**Exit:** stable on one and two monitor setups, including mixed DPI.

## M3 - Dock and launcher
- [x] Pinned app model.
- [x] Running app indicators.
- [x] Launch from Start Menu shortcuts.
- [x] Search and keyboard navigation.
- [x] Dock placement and auto-hide policy.
- [x] App launch error reporting.

**Exit:** everyday app launching works without interfering with Windows taskbar.

## M4 - Window tools
- [x] Enumerate eligible top-level windows.
- [x] Focus/minimize/maximize/restore.
- [x] Move windows between displays.
- [x] Basic tiling presets.
- [x] Graceful handling of protected/elevated windows.
- [x] Tests for display disconnect and window destruction races. (Limitations: docs/WINDOW_TOOLS.md.)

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
