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
    IsWindow, IsZoomed, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPos, ShowWindow,
};

/// Gap between tiles, in DIPs.
const GAP_DIP: i32 = 6;

thread_local! {
    /// Windows WiMac minimised, most recent last, for Win+Alt+R. Per UI
    /// thread; handles are re-validated before use.
    static MINIMISED: std::cell::RefCell<Vec<isize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Pure: the window after `current` in `windows` (Z-order), wrapping.
pub fn next_after(windows: &[isize], current: isize) -> Option<isize> {
    match windows.iter().position(|&w| w == current) {
        Some(i) if windows.len() > 1 => Some(windows[(i + 1) % windows.len()]),
        Some(_) => None,
        None => windows.first().copied(),
    }
}

/// Pure: pop the most recent window that is still `restorable`, dropping
/// stale entries (closed or already restored) on the way.
pub fn pop_restorable(stack: &mut Vec<isize>, restorable: impl Fn(isize) -> bool) -> Option<isize> {
    while let Some(w) = stack.pop() {
        if restorable(w) {
            return Some(w);
        }
    }
    None
}

fn hwnd(w: isize) -> HWND {
    HWND(w as *mut _)
}

/// Still a live, minimised window?
fn is_minimised(w: isize) -> bool {
    // SAFETY: read-only queries; a stale handle simply returns false.
    unsafe { IsWindow(Some(hwnd(w))).as_bool() && IsIconic(hwnd(w)).as_bool() }
}

/// Minimise the foreground window and remember it for restore.
pub fn minimise() -> Result<(), String> {
    let w = target()?;
    // SAFETY: plain window-state change on a top-level window.
    let _ = unsafe { ShowWindow(w, SW_MINIMIZE) };
    MINIMISED.with(|m| {
        let mut m = m.borrow_mut();
        m.retain(|&x| x != w.0 as isize);
        m.push(w.0 as isize);
        // Bounded: only the recent history matters.
        if m.len() > 32 {
            m.remove(0);
        }
    });
    Ok(())
}

/// Restore the window WiMac minimised most recently; otherwise the top-most
/// minimised app window.
pub fn restore_last() -> Result<(), String> {
    let w = MINIMISED
        .with(|m| pop_restorable(&mut m.borrow_mut(), is_minimised))
        .or_else(|| {
            crate::running::all_app_windows()
                .into_iter()
                .map(|a| a.window)
                .find(|&w| is_minimised(w))
        })
        .ok_or("No minimised windows to restore.")?;
    crate::running::activate(w);
    Ok(())
}

/// Focus the next window of the same app as the foreground window.
pub fn cycle_app_windows() -> Result<(), String> {
    let current = target()?;
    let mut pid = 0u32;
    // SAFETY: valid out-pointer.
    unsafe { GetWindowThreadProcessId(current, Some(&mut pid)) };
    let path = crate::audio::process_path(pid).ok_or("Couldn't identify the app.")?;
    let key = crate::running::path_key(&path);
    let mut windows: Vec<isize> = crate::running::all_app_windows()
        .into_iter()
        .filter(|a| crate::running::path_key(&a.path) == key)
        .map(|a| a.window)
        .collect();
    // Stable order (by handle) so repeated presses walk every window instead
    // of bouncing between the top two in Z-order.
    windows.sort_unstable();
    match next_after(&windows, current.0 as isize) {
        Some(next) => {
            crate::running::activate(next);
            Ok(())
        }
        None => Err("This app has only one window.".into()),
    }
}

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
    // The window may have closed since the shortcut was pressed.
    // SAFETY: read-only validity check.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err("The window closed.".into());
    }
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
mod tests {
    use super::*;

    #[test]
    fn cycling_walks_every_window_and_wraps() {
        let w = [10, 20, 30];
        assert_eq!(next_after(&w, 10), Some(20));
        assert_eq!(next_after(&w, 30), Some(10));
        assert_eq!(
            next_after(&w, 99),
            Some(10),
            "unknown current: start at first"
        );
        assert_eq!(next_after(&[10], 10), None, "single window");
        assert_eq!(next_after(&[], 10), None);
    }

    #[test]
    fn restore_skips_stale_entries() {
        let mut stack = vec![1, 2, 3, 4];
        // 4 closed, 3 already restored, 2 still minimised.
        let got = pop_restorable(&mut stack, |w| w == 2 || w == 1);
        assert_eq!(got, Some(2));
        assert_eq!(stack, [1], "stale entries dropped, older ones kept");
        assert_eq!(pop_restorable(&mut vec![5], |_| false), None);
    }

    #[test]
    fn actions_on_a_closed_window_fail_cleanly() {
        // A handle that no longer refers to a window (destroyed between the
        // shortcut and the action) must produce a message, not a panic.
        let gone = HWND(0x7FFF_FFF0usize as *mut _);
        assert_eq!(
            place(gone, Rect::default()).unwrap_err(),
            "The window closed."
        );
        assert!(!is_minimised(0x7FFF_FFF0));
    }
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
