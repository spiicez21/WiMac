# WiMac Architecture

## 1. High-level design

Use a modular process architecture. Start with the fewest processes needed; split modules only when isolation or lifecycle independence justifies the added complexity.

```text
+------------------------------------------------------+
|                    WiMac Experience                  |
|                                                      |
|  Top Bar     Dock      Launcher      Settings        |
|       \       |          |              /            |
|        +------+----------+-------------+             |
|                       |                              |
|                 Local IPC                            |
|                       |                              |
|                 Rust Core                            |
|     State / Events / Config / Lifecycle / Logging    |
|                       |                              |
|              Platform Abstraction                    |
|                       |                              |
|              Windows Integration                     |
|      Win32 / COM / WinRT / DWM / Shell APIs           |
+-----------------------|------------------------------+
                        |
                  Windows 11
```

## 2. Recommended workspace

```text
WiMac/
├── Cargo.toml
├── rust-toolchain.toml
├── CLAUDE.md
├── crates/
│   ├── wimac-core/
│   ├── wimac-config/
│   ├── wimac-events/
│   ├── wimac-ipc/
│   ├── wimac-platform/
│   ├── wimac-launcher/
│   └── wimac-windowing/
├── native/
│   └── win32-bridge/
├── apps/
│   ├── wimac-bar/
│   ├── wimac-dock/
│   ├── wimac-launcher/
│   └── wimac-settings/
├── assets/
├── installer/
├── tests/
└── docs/
```

This is a proposed structure. Create crates only when a working vertical slice needs them; avoid empty scaffolding for every future idea.

## 3. Language boundaries

### Rust
- Core lifecycle and orchestration.
- Application state and event model.
- Configuration parsing, validation, migration.
- IPC message definitions and validation.
- Launcher search/index model.
- Window-management policy and abstractions.
- Structured logging and diagnostics.

### C/C++
- Narrow Win32/COM integration when required.
- Native hooks or APIs that are awkward or unsupported in the selected Rust bindings.
- Any C ABI boundary must be small, documented, and versioned.

Do not duplicate business logic in C++. Keep C++ as a platform bridge.

## 4. Rendering strategy

Evaluate options with a small proof of concept before committing:
- DirectComposition for composed visual surfaces.
- Direct2D for 2D drawing.
- WinUI 3 for controls and accessibility where appropriate.
- DWM APIs for supported window attributes and composition behavior.

Do not assume one rendering stack is best for every component. Document the choice and its costs in an ADR.

## 5. IPC

- Prefer a local named-pipe design on Windows for cross-process communication.
- Restrict pipe access to the current interactive user.
- Define typed, versioned messages.
- Validate message size, version, and fields.
- Include request IDs and explicit error responses.
- Avoid exposing a network listener for local desktop coordination.

## 6. Events and state

Use event-driven updates for:
- Window create/destroy/focus changes.
- Display topology and DPI changes.
- Session lock/unlock and power state.
- Configuration changes.
- Application launch results.

Use polling only when no reliable event source exists. If polling is unavoidable, document interval, cost, and cancellation behavior.

## 7. Lifecycle and recovery

- Core starts optional UI components.
- A component failure is logged and surfaced without crashing the entire desktop layer.
- Core supports graceful shutdown and restart.
- Startup registration is opt-in and reversible.
- Safe mode disables optional modules and custom effects.
- The ordinary Windows desktop remains usable if WiMac is stopped.

## 8. Data and configuration

- Use TOML for human-editable configuration unless an ADR selects another format.
- Include a schema/config version.
- Validate values and apply defaults.
- Preserve invalid configuration as a timestamped backup before recovery.
- Store user data under an appropriate per-user application data directory.
- Never store secrets in config.

## 9. Testing layers

- Unit tests: state, config, search, message validation.
- Integration tests: IPC, lifecycle, Windows API wrappers.
- UI tests: keyboard, DPI, multi-monitor, focus behavior.
- Manual tests: session lock, sleep/resume, display reconnect, elevated windows, app crashes.
- Performance tests: startup, idle CPU, memory, wakeups, frame pacing.
