# WiMac Product Specification

## 1. Vision

WiMac is a lightweight, native Windows desktop experience that combines the clarity and polish of modern macOS interaction patterns with Windows application compatibility and desktop flexibility.

WiMac is not an operating system and does not replace the Windows kernel, drivers, or application platform. It is a desktop environment layer running on Windows.

## 2. Target users

- Windows users who prefer a clean, cohesive desktop.
- Developers and power users who want fast keyboard-driven workflows.
- Users with multiple monitors and frequent window/workspace switching.
- Users who value low idle resource usage and predictable behavior.

## 3. Product principles

1. Native first: use Windows facilities instead of recreating system services.
2. Lightweight by design: measure resource use and avoid unnecessary work.
3. Reversible: the user can disable or exit WiMac at any time.
4. Modular: bar, dock, launcher, widgets, and window tools should fail independently where practical.
5. Accessible: keyboard navigation, high contrast, scaling, and reduced motion.
6. Honest compatibility: unsupported Windows versions and APIs must be clearly documented.
7. Original design: take inspiration from interaction patterns, not proprietary visual assets.

## 4. Initial release scope (MVP)

### Must have
- WiMac background core with clean startup and shutdown.
- Top bar window with app menu area, clock/date, and configurable status items.
- Dock window with pinned apps, running-app indicators, and launch behavior.
- App launcher with search over installed applications and user-pinned shortcuts.
- Basic window actions: focus, minimize, maximize, close, and move to display.
- Multi-monitor awareness and per-monitor DPI handling.
- Settings stored in a versioned configuration format.
- Tray icon and safe exit/restart controls.
- Installer/uninstaller that does not replace Explorer or modify critical shell behavior.

### Should have
- Keyboard shortcuts and command palette.
- Basic window tiling presets.
- Notification center integration, subject to Windows API support.
- Theme controls: light, dark, accent, transparency, reduced motion.
- Workspace UI that reflects Windows virtual desktops where supported.

### Not in MVP
- Replacing Explorer.exe or the Windows shell.
- Replacing the Windows taskbar globally.
- Custom compositor or graphics driver.
- A full file manager.
- Custom Wi-Fi/Bluetooth/brightness system controls that duplicate privileged Windows settings.
- macOS application compatibility.
- Kernel drivers or system service modifications.

## 5. Feature definitions

### Top bar
A configurable, per-monitor-aware desktop bar. It may show app context, clock, system status, and WiMac menus. It must not impersonate Apple's menu bar or use Apple's branding.

### Dock
A launcher and task switch surface. Supports pinned apps, running indicators, hover/focus states, keyboard navigation, and configurable placement. Animation must respect reduced-motion settings.

### Launcher
Searches known application shortcuts and user-pinned entries. Search must be cancellable, incremental, and responsive. Avoid indexing the entire disk in the MVP.

### Window tools
Use documented Windows APIs. Detect and handle elevated windows, protected windows, UWP/packaged apps, and other limitations gracefully. Never promise control over windows Windows does not permit the process to manage.

### Settings
Versioned TOML or another explicitly selected format. Validate on load, preserve user data, and provide safe defaults when a config is invalid.

## 6. UX requirements

- Default visual style: minimal, calm, translucent only where it remains legible.
- Support 100%, 125%, 150%, 175%, and 200% display scaling.
- Support multiple monitors with different DPI values and orientations.
- All primary actions must be keyboard accessible.
- Provide visible focus states.
- Respect Windows theme and reduced-motion preferences where feasible.
- Avoid excessive blur, shadows, and perpetual animation.

## 7. Non-functional requirements

- Windows 11 x64 is the initial baseline.
- ARM64 is a future compatibility target, not an MVP promise.
- No network connection is required for core desktop functionality.
- Startup and idle resource use must be benchmarked.
- Crashes in optional UI modules should not take down the core.
- Logs must be user-readable and easy to export for troubleshooting.

## 8. MVP acceptance criteria

- User can install and uninstall without losing the standard Windows desktop.
- WiMac can start, stop, and restart without rebooting.
- Top bar and dock work across at least two monitors with mixed DPI.
- Launcher opens installed desktop applications from indexed shortcuts.
- Core remains responsive when an optional UI module crashes.
- Config corruption falls back safely and preserves a recoverable copy.
- Automated tests cover core state transitions and configuration validation.
- A documented manual test checklist passes on a clean Windows 11 installation.
