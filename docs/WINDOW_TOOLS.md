# Window tools

All shortcuts act on the **foreground window** and use the monitor's work area, so they never cover the taskbar, the WiMac bar or the dock. Tiles leave 6 DIP gaps and line up on the window's *visible* edges: Windows 11's invisible resize borders are compensated.

| Shortcut | Action |
|---|---|
| Win+Alt+← / → | Left / right half |
| Win+Alt+↑ | Maximise |
| Win+Alt+↓ | Centre at 60% of the work area |
| Win+Alt+1 / 2 / 3 / 4 | Top-left / top-right / bottom-left / bottom-right quarter |
| Win+Alt+N | Move to the next display, keeping relative position and size (stays maximised if it was) |
| Win+Alt+M | Minimise |
| Win+Alt+R | Restore the window WiMac minimised most recently; otherwise the top-most minimised window |
| Win+Alt+` | Next window of the same app |

If another app already owns a shortcut, WiMac logs that and skips it. For example, Windows 11 itself uses Win+Alt+K to mute the microphone, which is why the quarters use number keys.

## Limitations

- **Administrator (elevated) apps.** Windows' UIPI doesn't let a normal process move or resize windows of apps running as administrator. WiMac shows a notice, "Can't move \<app>: it's running as administrator.", and makes no change. Running WiMac elevated would lift this, but that isn't supported.
- **Protected and system windows** (the lock screen, UAC prompts, some shell surfaces) aren't eligible. Only visible, unowned, non-tool, uncloaked app windows are acted on.
- **Windows that close mid-action** produce "The window closed." and no change. Handles are re-checked right before every action.
- **Displays that disappear mid-move** (an empty work area) leave the window where it is.
- **Per-monitor-DPI apps** resize themselves when they arrive on a display with a different scale. WiMac places them twice to restore the intended size. Apps that don't respond to the second placement may end up slightly off.
- **Minimise history** covers only windows minimised *with Win+Alt+M* while WiMac runs. Otherwise restore falls back to the top-most minimised window.
- **Store (UWP) apps** host their windows in `ApplicationFrameHost`. Snapping works, but "next window of the same app" groups all Store apps together.
- **Not yet verified on hardware:** Win+Alt+N with two or more displays, and mixed-DPI moves. The development machine has a single display.

## Virtual desktops

When you have more than one Windows virtual desktop, the bar shows one pill per desktop, with the current one highlighted. Click a pill to switch to that desktop, or **+** to create one. **Win+Alt+PageUp / PageDown** go to the previous / next desktop. Settings > Bar > "Show desktops in the bar" sets when it appears: Auto (more than one desktop), Always or Never.

Jumping more than one desktop away is instant. Windows only switches one desktop at a time, so WiMac turns off animation effects for this session only, about half a second, and never saves the change. One-step moves keep the usual slide.

WiMac reads the desktop list from Explorer's per-user registry state (read-only, change-notified) and switches by sending the standard Win+Ctrl+← / → / D shortcuts. It doesn't use Windows' undocumented virtual-desktop interfaces (see docs/M6_PLAN.md). Switching doesn't work while an app running as administrator is in front: Windows blocks simulated keys to elevated apps, and WiMac shows a notice instead.

## Today panel

**Win+Alt+T** opens the Today panel: a month calendar (Monday first, with arrows to change month) and live CPU, memory, battery and uptime figures, plus a button for Windows' notification centre. Settings > Bar > "Clicking the clock opens" can make the bar's clock open it too (the default stays Windows' notification centre). Everything is local, and CPU use is only sampled while the panel is open.

WiMac Settings > Bar and widgets has an **Open** button for the Today panel. The same section has an opt-in **Widgets in the desktop right-click menu** switch, which adds "WiMac widgets" to the desktop's right-click menu (it runs `wimac.exe --today`). On Windows 11 the entry appears under **Show more options**, because only packaged apps can add to the compact menu. Turning the switch off, or uninstalling, removes it.

**Why Win+Alt+T might not work:** another app may already own the shortcut. WiMac then skips it and writes the reason to `%LOCALAPPDATA%\WiMac\logs\wimac-bar.log`. The Settings button and the right-click entry still work.

## Shortcut conflicts

If another app already uses a Win+Alt shortcut, WiMac uses **Ctrl+Win+Alt** with the same key instead, and records which one it chose in `%LOCALAPPDATA%\WiMac\logs\wimac-bar.log`. Common owners:
- **Xbox Game Bar:** Win+Alt+R (record), Win+Alt+T (recording timer), Win+Alt+M (microphone). Change them in Game Bar > Settings > Shortcuts, or use WiMac's Ctrl+Win+Alt versions.
- **Window managers and launchers** (Raycast, PowerToys and similar) may take Win+Alt+arrows or number keys.

## Desktop overview

**Win+Alt+Tab** (or Ctrl+Win+Alt+Tab if another app owns it) shows every virtual desktop as a card with the icons of the apps open on it. The current desktop is marked with a dot. Use ← / → and Enter, a number key 1–9, or a click to switch; Esc or clicking away closes it. Windows are matched to desktops with Windows' documented `IVirtualDesktopManager`. The list is gathered once when the overview opens, with no polling.

## The island (notch)

Besides now playing and notifications, the island shows:
- **Volume:** a short card with the level when you change it (keys, mixer or another app).
- **Charging and low battery:** a green card when you plug in; amber below 15% and red below 5% while on battery.
- **Microphone and camera in use:** an orange (microphone) and green (camera) dot on the notch while any app uses them. The notch appears just for the dots when nothing is playing. WiMac reads the same per-user record Windows' own privacy indicator uses, read-only and event-driven.
- **Live activities from modules**, such as the Pomodoro timer counting down, while nothing is playing (needs the module's `island` permission).

Turn off the cards with `island.status = false` and the dots with `island.privacy = false` in `config.toml`.

Caps Lock and input-language indicators are left out on purpose: watching them system-wide would need a global keyboard hook, which sees every key you type.

**Quick actions:** right-click the notch, or the clock in the bar, for:
- **5, 10 or 25-minute timers.** The countdown shows in the notch, and when it ends you get a "Timer done" card and the system sound.
- **Focus:** WiMac stops popping up new notifications (Windows still keeps them in its notification centre), and a moon shows on the notch. Focus also turns on by itself while Windows' Do Not Disturb is on.
