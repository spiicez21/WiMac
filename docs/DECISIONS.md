# WiMac Architecture Decision Records

Keep a short record of important decisions. Add a new dated section rather than silently rewriting history.

## ADR-001: Companion layer before shell replacement
**Status:** Accepted

**Decision:** MVP runs alongside Explorer and the Windows taskbar.

**Reason:** This reduces recovery risk, improves compatibility, and lets users exit WiMac without losing access to the normal desktop.

**Revisit when:** The companion layer is stable and a separate shell-integration proposal includes rollback and recovery testing.

## ADR-002: Rust core with narrow native bridge
**Status:** Accepted

**Decision:** Rust owns orchestration and application logic. C/C++ is limited to Windows integration that has a clear technical need.

**Reason:** Strong memory-safety defaults and a clear boundary around platform-specific code.

## ADR-003: No Electron in the core experience
**Status:** Accepted

**Decision:** Do not use Electron or a browser runtime for the always-running desktop core.

**Reason:** Runtime footprint and background resource use are central product constraints. A future exception requires a measured justification.

## ADR-004: Rendering technology remains proof-of-concept driven
**Status:** Proposed

**Decision:** Compare DirectComposition, Direct2D, and WinUI 3 with a small prototype before selecting the primary rendering approach.

**Reason:** The best choice depends on component requirements, accessibility, animation, DPI behavior, and maintenance cost.
