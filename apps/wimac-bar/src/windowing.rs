//! Window tools: snap the foreground window to a tile, or move it to the next
//! monitor. Geometry is pure and tested in `wimac_core::tiling`; this module
//! applies it through documented Win32 calls.
//!
//! Windows refuses to let a normal process move windows of apps running as
//! administrator (UIPI) and some system windows. Those failures come back as
//! a plain-language message for the notice instead of failing silently.

use wimac_core::tiling::{Tile, move_between, tile_rect, with_invisible_borders};
use wimac_platform::win::Win32DisplayProvider;
use wimac_platform::{DisplayProvider, Rect};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsZoomed, SW_MAXIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow,
};

/// Gap between tiles, in DIPs.
const GAP_DIP: i32 = 6;

fn to_rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// A user-facing name for a window: the app's description, else its title.
fn window_name(hwnd: HWND) -> String {
    let mut pid = 0u32;
    // SAFETY: valid out-pointer; read-only queries.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if let Some(name) =
        crate::audio::process_path(pid).and_then(|p| crate::audio::file_description(&p))
    {
        return name;
    }
    let mut buf = [0u16; 128];
    // SAFETY: valid buffer for the window's title.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    let title = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    if title.is_empty() {
        "this window".into()
    } else {
        title
    }
}

/// The window to act on: the foreground app window, not WiMac's own.
fn target() -> Result<HWND, String> {
    // SAFETY: no preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    let mut pid = 0u32;
    // SAFETY: valid out-pointer.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if hwnd.is_invalid() || pid == std::process::id() || !crate::running::is_app_window(hwnd) {
        return Err("Select a window first, then use the shortcut.".into());
    }
    Ok(hwnd)
}

fn work_area(hwnd: HWND) -> Option<Rect> {
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid window; correctly sized out-struct.
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(mon, &mut mi)
            .as_bool()
            .then(|| to_rect(mi.rcWork))
    }
}

fn frame_and_bounds(hwnd: HWND) -> Option<(Rect, Rect)> {
    let (mut frame, mut bounds) = (RECT::default(), RECT::default());
    // SAFETY: valid window; out-pointers of the stated sizes.
    unsafe {
        GetWindowRect(hwnd, &mut frame).ok()?;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut bounds as *mut _ as *mut _,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            bounds = frame;
        }
    }
    Some((to_rect(frame), to_rect(bounds)))
}

/// Place `hwnd` so its *visible* edges match `visible`.
fn place(hwnd: HWND, visible: Rect) -> Result<(), String> {
    let (frame, bounds) = frame_and_bounds(hwnd).ok_or("The window closed.")?;
    let r = with_invisible_borders(visible, frame, bounds);
    // SAFETY: repositioning a top-level window; failure is reported below.
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            None,
            r.left,
            r.top,
            r.width() as i32,
            r.height() as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if ok.is_err() {
        // SAFETY: reads this thread's last error from SetWindowPos.
        let err = unsafe { GetLastError() };
        let name = window_name(hwnd);
        return Err(if err == ERROR_ACCESS_DENIED {
            format!("Can't move {name}: it's running as administrator.")
        } else {
            format!("Can't move {name}: Windows didn't allow it.")
        });
    }
    Ok(())
}

/// Snap the foreground window to `tile` on its current monitor.
pub fn snap(tile: Tile) -> Result<(), String> {
    let hwnd = target()?;
    if tile == Tile::Fill {
        // A real maximise: the app knows it is maximised (title-bar button etc.).
        // SAFETY: plain window-state change on a top-level window.
        let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
        return Ok(());
    }
    // SAFETY: plain window-state queries/changes on a top-level window.
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let work = work_area(hwnd).ok_or("Couldn't find the window's display.")?;
    // SAFETY: valid window.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
    place(hwnd, tile_rect(work, tile, GAP_DIP * dpi / 96))
}

/// Move the foreground window to the next display (left to right, wrapping).
pub fn to_next_display() -> Result<(), String> {
    let hwnd = target()?;
    let mut displays = Win32DisplayProvider.displays().map_err(|e| e.to_string())?;
    if displays.len() < 2 {
        return Err("Only one display is connected.".into());
    }
    displays.sort_by_key(|d| (d.bounds.left, d.bounds.top));
    let from = work_area(hwnd).ok_or("Couldn't find the window's display.")?;
    let i = displays
        .iter()
        .position(|d| d.work_area == from)
        .unwrap_or(0);
    let to = displays[(i + 1) % displays.len()].work_area;
    // SAFETY: plain window-state query/changes on a top-level window.
    let maximised = unsafe { IsZoomed(hwnd).as_bool() };
    if maximised {
        // SAFETY: as above.
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    let (_, bounds) = frame_and_bounds(hwnd).ok_or("The window closed.")?;
    let visible = move_between(bounds, from, to);
    // Twice: per-monitor-DPI apps resize themselves on arrival at a monitor
    // with a different scale; the second call restores the intended size.
    place(hwnd, visible)?;
    place(hwnd, visible)?;
    if maximised {
        // SAFETY: as above.
        let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
    }
    Ok(())
}

#[cfg(test)]
mod live {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
        WS_OVERLAPPEDWINDOW,
    };
    use windows_core::w;

    /// Snap a temporary window of our own and check its *visible* edges land
    /// exactly on the requested tile (invisible borders compensated).
    #[test]
    #[ignore = "creates a real window briefly"]
    fn visible_edges_match_the_tile() {
        // Same DPI awareness as the bar process (real, unscaled coordinates).
        wimac_platform::win::enable_per_monitor_dpi_awareness();
        // SAFETY: test-owned window, destroyed at the end.
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("WiMac tiling test"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                400,
                300,
                None,
                None,
                None,
                None,
            )
            .expect("window");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let work = work_area(hwnd).expect("work area");
            let want = tile_rect(work, Tile::Left, 8);
            place(hwnd, want).expect("place");
            let (_, bounds) = frame_and_bounds(hwnd).expect("bounds");
            eprintln!("TILE want={want:?} got={bounds:?}");
            let _ = DestroyWindow(hwnd);
            assert!((bounds.left - want.left).abs() <= 1 && (bounds.right - want.right).abs() <= 1);
            assert!((bounds.top - want.top).abs() <= 1 && (bounds.bottom - want.bottom).abs() <= 1);
        }
    }
}
