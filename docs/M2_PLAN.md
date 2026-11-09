# M2 Plan: Top bar vertical slice

## Visual spec (v1)

The goal is a calm, modern bar that feels native on Windows 11 and is clearly WiMac's own design, not a copy of macOS.

| Element | Spec |
|---|---|
| Placement | Flush along the top edge of every monitor, full width. Height 30 DIP (scaled per monitor DPI) |
| Material | Frosted glass: a system blurred-backdrop layer (`HostBackdropBrush`) under a tint, dark `#1C1C1E` at 60% and light `#F6F6F8` at 60%. Panels use 80% fills. Opaque when Windows transparency effects are off |
| Edge | One hairline at the bottom: dark `#FFFFFF` at 8%, light `#000000` at 8% |
| Text | Segoe UI Variable Text 12.5 DIP. Primary text is dark `#F5F5F7` / light `#1D1D1F`, and secondary text uses the primary colour at 78% opacity (dark) or 70% (light). A unit test checks WCAG contrast against a worst-case backdrop |
| Left | WiMac mark (an original 4-square glyph, 12 DIP) then "WiMac" in semibold. This area becomes the app context area in M3 |
| Right | Date and time, `Mon 9 Nov   15:42`, using the user's locale and 24-hour setting |
| Theme | Follows the Windows app theme (`AppsUseLightTheme`, read only) and switches live on `WM_SETTINGCHANGE "ImmersiveColorSet"`. A config value can override it |
| Motion | No idle animation. Later animations respect `SPI_GETCLIENTAREAANIMATION` or the config value |
| Wakeups | Once per minute, aligned to the minute, plus OS events. No polling |

## Panel layout rules

Panels stay compact, like Windows 11 flyouts, and use no more space than their content needs:
- 12 DIP padding, 32 DIP square icon buttons, and rows 40 to 52 DIP tall.
- No header if the panel has a single purpose (for example Volume, which is one row of about 272×52 DIP).
- Headers only where a panel has several sections.
- Width just fits the content, 272 to 320 DIP.

## Slices

| # | Branch | Scope |
|---|---|---|
| 1 | `m2/bar-window` | `apps/wimac-bar`: per-monitor bars, the visual spec above, live theme switching, locale-aware date and time, DPI and topology rebuild. Removes `apps/poc-render` (its results are kept in the M0 report and its code in git history) |
| 2 | `m2/appbar` | Reserve screen space with `SHAppBarMessage`, so maximized windows sit below the bar. The bar is unregistered on exit, and Windows also drops it if the process dies. Controlled by config `bar.reserve_space` (default on) |
| 3 | `m2/a11y-keyboard` | UIA fragment tree (mark, clock) and keyboard focus with a visible focus ring. High-contrast fallback with solid system colours |
| 4 | `m2/core-supervision` | Core launches the bar as a child process, restarts it after a crash with backoff, and skips it in safe mode |

**Exit (from the ROADMAP):** stable on one-monitor and two-monitor setups, including mixed DPI. Two-monitor testing needs hardware we don't have; it stays open.

## Known issues

- ~~Acrylic not visible~~ **Fixed 2026-11-09.** The DWM system backdrop only renders on active windows, so the bar and panels now use a Windows.UI.Composition `HostBackdropBrush` layer behind the DirectComposition content (`apps/wimac-bar/src/backdrop.rs`). Verified by sampling pixels: with the glass off, the bar is a uniform #2D2D2E; with it on, the colour varies with the wallpaper behind it. When Windows "Transparency effects" is off, the bar and panels stay opaque.
- Overlapping the desktop: fixed by slice 2 (app bar registration).

## Done

- Slice 2 (app bar): the reservation was verified on 2026-11-09. While the bar runs, the work area starts at y = 30 DIP, and it goes back to 0 after exit. Re-placing on `ABN_POSCHANGED` only happens when the allowed strip actually changes. The first version re-registered on every notification, which made a feedback loop: about 40 ms of CPU per second while idle. After the fix, idle CPU over 10 s measured 0 ms.
