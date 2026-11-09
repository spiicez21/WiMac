# WiMac Test Plan

## Automated
- Configuration parse, validation, defaults, migration, and backup.
- Core state transitions and shutdown.
- IPC schema/version/size validation.
- Launcher search and shortcut parsing.
- Window event model and race handling.
- Error handling for unavailable Windows APIs.

## Manual Windows matrix
- Windows 11 clean install.
- Single display at 100%, 125%, 150%, 175%, 200% scaling.
- Dual displays with mixed scaling.
- Portrait + landscape display arrangement.
- Display hot-plug and disconnect.
- Sleep/resume.
- Lock/unlock.
- Explorer restart.
- WiMac core crash and UI module crash.
- Elevated application windows.
- Full-screen applications and games.
- Remote desktop session where available.
- High contrast and reduced motion.
- Uninstall while WiMac is running and after reboot.

## Performance methodology
Record:
- Hardware and Windows build.
- WiMac version and enabled modules.
- Idle CPU average over five minutes.
- Working set and private bytes.
- Process count and thread count.
- Wakeups/timer activity where measurable.
- Startup time over at least five runs.
- UI frame pacing during a repeatable animation.

Never publish a performance claim without the measurement method and hardware details.
