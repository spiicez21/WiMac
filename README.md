# WiMac

**WiMac** is a native, performance-focused, macOS-inspired desktop environment for Windows, built around a Rust core and carefully scoped C/C++ Windows integrations.

This starter pack defines the product, architecture, engineering constraints, milestones, and Claude Code workflow. It is a planning and implementation harness, not a finished desktop shell.

## Product direction

- Target OS: Windows 11 first.
- Initial delivery: companion desktop layer that coexists with Explorer and the Windows taskbar.
- Long-term direction: optional deeper shell integration, only after reliability, recovery, and compatibility are proven.
- Core: Rust.
- Native integration: C++/Win32 where Rust bindings or existing libraries are insufficient.
- Rendering: evaluate DirectComposition, Direct2D, and WinUI 3 per component. Avoid introducing a heavyweight web runtime.
- Design: original interface language inspired by macOS conventions, not a pixel-for-pixel copy.

## Start with Claude Code

1. Extract this archive into a new repository.
2. Open the repository root in a terminal.
3. Start Claude Code.
4. Ask it to read `CLAUDE.md` and `docs/PRODUCT_SPEC.md`.
5. Begin with the first milestone in `docs/ROADMAP.md`.

## Important

Do not attempt to replace Explorer, the taskbar, login shell, or system-critical components in the first release. WiMac must always have a safe exit path back to the normal Windows desktop.
