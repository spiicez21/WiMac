# Installing and uninstalling WiMac

WiMac installs **for your account only** and needs no administrator rights. It is a companion layer: Explorer and the Windows taskbar stay as they are, and nothing about your shell, sign-in or taskbar settings is changed.

## Build a package

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package.ps1
```

This creates `dist\WiMac-<version>\` (and a `.zip`) containing `wimac.exe`, `wimac-bar.exe` and `wimac-setup.exe`.

## Install

Run `wimac-setup.exe` from the package folder. A setup window (rounded, frosted-glass Windows 11 style) shows a short splash, then four steps: **Welcome** (what WiMac is, plus a beta warning), **Terms** (must be accepted to continue), **Privacy** and **Options**. "Start WiMac when I sign in" is **off** by default. The uninstaller uses the same window and asks before deleting your settings (also off by default).

| What | Where |
|---|---|
| Program files | `%LOCALAPPDATA%\Programs\WiMac\` |
| Start-menu shortcut | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WiMac.lnk` |
| Installed-apps entry | `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\WiMac` |
| Start at sign-in (only if chosen) | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `WiMac` |
| Desktop right-click "WiMac widgets" (only if turned on in Settings) | `HKCU\Software\Classes\DesktopBackground\Shell\WiMacWidgets` |

Settings and logs live separately in `%LOCALAPPDATA%\WiMac\` and are created by WiMac itself, not by setup.

Running setup again upgrades in place. A running WiMac is asked to quit first (`wimac.exe --quit`).

Unattended: `wimac-setup.exe --silent [--start-at-login] [--dir <folder>]`.

## Uninstall

Use **Settings > Apps > Installed apps > WiMac > Uninstall**, or run `wimac-setup.exe --uninstall` from the install folder. It asks whether to also remove your settings and logs. The default answer is **No**, so a reinstall keeps them.

Uninstall stops WiMac, then removes the Run value, the shortcut, the program folder and the Installed-apps entry. It keeps going after a failure (for example, a locked file) so the entry and the shortcut are never left half-removed, then reports the problem.

Because a running program can't delete itself, uninstall continues from a temporary copy (`%TEMP%\wimac-uninstall-<pid>.exe`). Windows clears that copy along with other temporary files.

Unattended: `wimac-setup.exe --uninstall --silent [--remove-data]`.

## Recovery

If WiMac misbehaves after installing:

1. `wimac.exe --quit`, or end `wimac.exe` in Task Manager. Explorer and the taskbar are unaffected either way.
2. `wimac.exe --safe-mode` starts it with default settings.
3. To stop it starting at sign-in, use Task Manager > Startup apps, or delete the `WiMac` value under the Run key above.
4. To remove it by hand: delete the four items in the install table, plus `%LOCALAPPDATA%\WiMac\` if you also want your settings gone.

## Testing

`apps/wimac-setup/src/plan.rs` tests the install and uninstall steps against a fake system: order, the start-at-login choice, data removal only when asked, continuing past a locked folder, and refusing an incomplete package. The real registry and shortcut code (`win.rs`) is checked by a manual install/uninstall run.

## Hiding the Windows taskbar (optional)

WiMac Settings > Dock > **Hide the Windows taskbar** is off by default. When it's on, the taskbar is hidden on all displays and its space goes to your apps. The Win key and the Start menu still work. The taskbar comes back whenever WiMac quits, crashes or starts in safe mode.

If it ever stays hidden:
1. Start and quit WiMac once (`wimac.exe`, then `wimac.exe --quit`). This restores it.
2. Otherwise, turn off "Automatically hide the taskbar" in Windows Settings > Personalization > Taskbar > Taskbar behaviors, then restart Explorer from Task Manager.
