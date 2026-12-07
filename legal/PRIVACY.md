# WiMac Privacy Policy

**DRAFT. Review with a qualified person before publishing.**

Last updated: 2026-12-07

**Short version:** WiMac collects nothing and sends nothing. Everything stays on your PC.

## What WiMac does not do

- No telemetry, analytics, crash reporting or usage tracking.
- No accounts, sign-in or advertising.
- No network connections of its own. (Windows features it shows, such as Wi-Fi or media apps, work as usual.)

## What WiMac reads on your PC, and why

| Data | Why | Stored? |
|---|---|---|
| Now-playing media (title, artist, artwork) | To show the media island | No, kept in memory only |
| New Windows notifications (app, title, text) | To show them in the island, if you allow notification access in Windows | No. Notification text is never written to logs |
| Open windows and installed apps | Dock, launcher and window tools | No |
| Audio, Wi-Fi, Bluetooth and battery status | The bar and Control Center | No |

## What WiMac stores on your PC

- Settings: `%LOCALAPPDATA%\WiMac\config.toml`
- Logs: `%LOCALAPPDATA%\WiMac\logs\` (technical events only, no notification text or window titles)

Uninstalling WiMac lets you delete both.

## Diagnostics export

Settings > About > Export only runs when you click it. It creates a folder on your Desktop with a report (WiMac and Windows versions, display setup), your config.toml and recent logs. Nothing is uploaded. You decide whether to share it.

## Contact

Questions: open an issue at https://github.com/spiicez21/WiMac/issues.
