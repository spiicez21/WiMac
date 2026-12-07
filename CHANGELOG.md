# Changelog

Versions use four parts: `major.minor.patch.build`. All 1.x releases are public betas until stated otherwise.

## [1.0.0.0] - unreleased

First public beta.

### Added
- **Menu bar:** frosted glass, app and status icons, clock, Control Center (Wi-Fi, Bluetooth, hotspot, cast), volume mixer with per-app volume and in-panel device switching.
- **Dock:** pinned and running apps, Store apps, animations, right-click menu, auto-hide.
- **Launcher:** app search (Win+Alt+Space).
- **Media island:** now playing with artwork glow, progress and controls, plus notifications.
- **Window tools:** halves, quarters, centre, maximise, move between displays, minimise and restore, cycle an app's windows.
- **WiMac Settings:** theme, accent, transparency, motion, dock and island options (Win+Alt+,).
- **Diagnostics export:** Settings > About > Export, local only.
- **Setup:** a per-user installer and uninstaller with no admin prompt, start at sign-in opt-in, and the option to keep or delete settings on uninstall.
- **Performance:** a regression check (`scripts/perf-baseline.ps1`). Idle CPU is about 0.4% of one core.
- **Media island:** a single notch with macOS-style flared corners that morphs into notifications.
- **Virtual desktops:** an indicator in the bar (click to switch, + to add, Win+Alt+PageUp/PageDown) and a desktop overview (Win+Alt+Tab) with each desktop's apps.
- **Widgets:** a Today panel with a calendar and CPU, memory, battery and uptime (Win+Alt+T). It can also open from the clock, and an opt-in "WiMac widgets" entry is available in the desktop right-click menu.
- **Hide the Windows taskbar** (opt-in): your original setting is restored on quit, on a crash and in safe mode.
- **Shortcut conflicts:** if another app owns a Win+Alt shortcut (Xbox Game Bar, window managers), WiMac uses Ctrl+Win+Alt instead. Setup shows the shortcuts you'll actually get.

### Known limitations
- Tested on one display only. Multi-monitor and mixed-DPI setups are unverified.
- New notifications reach the island within 15 s while you are active and within 60 s when you're away. Windows doesn't send notification events to unpackaged apps.
- Setup's window is not yet exposed to screen readers. Use `wimac-setup --silent` with assistive technology.
- The installer has been tested on the development PC only, not yet on a clean Windows 11 installation.
- Desktop switching sends the standard Win+Ctrl shortcuts, so it doesn't work while an app running as administrator is in front.
- On Windows 11, the desktop right-click entry appears under "Show more options".
