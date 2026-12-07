# M6 plan: advanced desktop experience

Status: proposal (2026-12-07). M6's exit criterion is "feature proposals backed by compatibility, security, and recovery analysis". So each item below has findings and a recommended shape, and only the first slice is built straight away.

Development machine: Windows 11 25H2, one display.

## 1. Virtual desktops: findings

| Need | Documented API | What WiMac can use |
|---|---|---|
| Is a window on the current desktop? | `IVirtualDesktopManager::IsWindowOnCurrentVirtualDesktop` | Yes, documented and stable |
| A window's desktop ID | `IVirtualDesktopManager::GetWindowDesktopId` | Yes |
| List desktops, find the current one | none | Read-only registry, see below |
| Desktop names | none | `...\VirtualDesktops\Desktops\{id}\Name` (present only once a desktop is renamed) |
| Switch, create or close desktops | none | The documented keyboard shortcuts, sent with `SendInput`: Win+Ctrl+← / →, Win+Ctrl+D, Win+Ctrl+F4 |
| Move another app's window to a desktop | `MoveWindowToDesktop` works only for the caller's own windows | Out of scope |

Registry: `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops`
- `VirtualDesktopIDs`: REG_BINARY, 16 bytes (a GUID) per desktop, in order.
- `CurrentVirtualDesktop`: REG_BINARY, 16 bytes.
- `Desktops\{GUID}`: per-desktop `Name` and `Wallpaper`. This can hold stale entries (seen on this machine), so `VirtualDesktopIDs` is the source of truth.

The **undocumented** `IVirtualDesktopManagerInternal` COM interfaces would allow direct switching. They are **rejected** because their IDs and layouts change between Windows builds (they changed again in 24H2 and 25H2), and a mismatch crashes the caller. That conflicts with "never make WiMac the only way to reach the desktop" and with the crash-safety rules.

**Change detection:** `RegNotifyChangeKeyValue` on the key, with an event waited on by a worker thread. It's event-driven, so there's no polling.

**Risks:** the registry layout is undocumented but has been unchanged since Windows 10 1803. If parsing fails, the indicator hides itself; nothing else depends on it. `SendInput` shortcuts are the same keys the user would press. They're ignored by elevated foreground windows (UIPI), and in that case WiMac shows a notice.

## 2. Slice 1: workspace indicator in the bar (build first)

- The bar shows one small pill per virtual desktop, between the app name and the status icons. The current desktop is filled with the accent colour. Renamed desktops show their name in the tooltip and accessibility name.
- Clicking a pill switches to that desktop, sending Win+Ctrl+← / → as many times as needed. A "+" at the end creates a desktop (Win+Ctrl+D).
- Shortcuts: Win+Alt+PageUp / PageDown for the previous / next desktop, if they're free.
- It hides itself when there is only one desktop (setting: Always / When more than one / Never). The default keeps today's bar unchanged for single-desktop users.
- It updates from registry change notifications, at zero idle cost.
- Tests: GUID-list parsing (empty, partial, odd lengths), current-index lookup, the switch plan (how many presses, which direction), and the visibility rule.

**Acceptance:** with 3 desktops, the pills match Task View. Clicking the third pill lands on desktop 3. Creating or closing a desktop in Task View updates the bar within a second. Idle CPU stays under 1%.

## 3. Slice 2: workspace overview (proposal)

A launcher-style overlay (Win+Alt+Tab) listing desktops with their names and their windows' app icons (windows grouped with `GetWindowDesktopId`). Clicking one switches to it. No live thumbnails, since DWM thumbnails of other desktops aren't available. Build it only after slice 1 has proven reliable.

## 4. Plugin/module contract (proposal)

- **v1 is out-of-process only.** A module is a separate executable that WiMac starts and supervises, like `wimac-bar`. It talks over a versioned, current-user-only named pipe with messages such as `hello{version, capabilities}`, `show_item`, `menu_action` and `notice`.
- **No in-process DLL plugins.** A crash in third-party code must not take down the bar, and DLL injection-style loading conflicts with the security rules.
- Modules are listed in `config.toml` (`[[module]] path=..., enabled=...`). They're disabled in safe mode and restarted with backoff by the existing supervisor.
- Input validation: size-limited frames, schema-checked JSON, unknown fields ignored, rate limits.
- Write an ADR before any code.

## 5. Optional widgets (proposal)

Widgets are panel content (clock, calendar, weather, system stats) shown in a "Today" panel opened from the clock. Each is off by default. Widgets that need the network (weather) ask first, and that's documented in PRIVACY.md, since WiMac currently makes no network connections. This builds on the module contract (section 4).

## 6. Deeper shell integration: feasibility study (proposal)

Replacing Explorer as the shell (the `Winlogon\Shell` value) is **not recommended**. It breaks the Start menu, notifications, Task View and the system tray hosts, and recovery needs safe-mode or registry access. ADR-015 (opt-in taskbar hiding) already covers the user-visible goal reversibly. Revisit only with a dedicated recovery design and an ADR.

## Order

1. Workspace indicator (slice 1): PR.
2. Plugin contract ADR, written only.
3. Workspace overview (slice 2).
4. Widgets, on top of the module contract.
5. Shell-integration study (section 6), turned into an ADR if the proposal is accepted.
