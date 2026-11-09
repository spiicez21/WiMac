# WiMac Engineering Rules

## Rust
- Stable toolchain.
- `cargo fmt` formatting.
- Clippy warnings treated as errors in CI where practical.
- Avoid unnecessary dependencies; justify each new dependency.
- Prefer explicit error types and `Result`.
- Avoid blocking the UI thread.
- Use bounded channels and cancellation-aware tasks.
- Keep `unsafe` small, documented, and reviewed.
- Do not use global mutable state without a documented reason.

## Windows integration
- Prefer documented and supported APIs.
- Check API availability and OS version before use.
- Handle access-denied and unsupported-window cases.
- Do not inject into other processes for ordinary features.
- Do not install drivers.
- Do not modify Explorer/taskbar/login shell in MVP.
- Keep registry writes out of MVP unless strictly necessary and explicitly approved.

## UI
- Separate view state from core state.
- Respect per-monitor DPI.
- Avoid layout assumptions tied to one screen size.
- Keyboard navigation is required for primary actions.
- Support reduced motion.
- Avoid continuous animation while idle.
- Ensure translucent surfaces retain sufficient contrast.

## Dependencies
For each dependency, record:
- Purpose.
- License.
- Maintenance/activity status.
- Runtime footprint.
- Security considerations.
- Whether Windows-native alternatives exist.

## Logging
- Structured logs with timestamps and module identifiers.
- No passwords, tokens, or unnecessary personal information.
- Provide a diagnostics export that the user explicitly initiates.
