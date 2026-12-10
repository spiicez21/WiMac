//! Reserve screen space for the bar with the documented app bar API
//! (`SHAppBarMessage`), so desktop icons and maximized windows sit below it.
//!
//! The reservation lasts only while the window is registered: it is removed in
//! [`unregister`] on normal exit, and Windows drops it automatically if the
//! window is destroyed (including when the process crashes). Nothing persistent
//! changes; the taskbar and its settings are not touched.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SetWindowPos,
};

use wimac_platform::Rect;

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    }
}

/// The rectangle to request: a strip `height` pixels tall at the monitor's top.
pub fn requested_rect(monitor: Rect, height: i32) -> Rect {
    Rect {
        bottom: monitor.top + height,
        ..monitor
    }
}

/// Register `hwnd` as a top-edge app bar on `monitor` and move it to the strip
/// Windows grants. `callback` is the message Windows uses for app bar
/// notifications. Returns the granted rectangle, or `None` if registration
/// failed (the bar then simply overlaps, as before).
pub fn register(hwnd: HWND, monitor: Rect, height: i32, callback: u32) -> Option<Rect> {
    let mut abd = data(hwnd);
    abd.uCallbackMessage = callback;
    // SAFETY: `abd` is a correctly sized APPBARDATA for a window we own.
    if unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } == 0 {
        return None;
    }
    Some(place(hwnd, query(hwnd, monitor, height)))
}

/// Ask Windows where the bar may go now (below any other top app bars).
pub fn query(hwnd: HWND, monitor: Rect, height: i32) -> Rect {
    let want = requested_rect(monitor, height);
    let mut abd = data(hwnd);
    abd.uEdge = ABE_TOP;
    abd.rc = RECT {
        left: want.left,
        top: want.top,
        right: want.right,
        bottom: want.bottom,
    };
    // SAFETY: correctly sized APPBARDATA for our registered window.
    unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut abd) };
    // QUERYPOS may move the top down; keep our height from the granted top.
    Rect {
        left: abd.rc.left,
        top: abd.rc.top,
        right: abd.rc.right,
        bottom: abd.rc.top + height,
    }
}

/// Commit `r` as the reserved strip and move the window there.
pub fn place(hwnd: HWND, r: Rect) -> Rect {
    let mut abd = data(hwnd);
    abd.uEdge = ABE_TOP;
    abd.rc = RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    // SAFETY: correctly sized APPBARDATA; repositioning our own window.
    unsafe {
        SHAppBarMessage(ABM_SETPOS, &mut abd);
        // App bars stay above ordinary windows (like the taskbar), so "show
        // desktop" (Win+D) can't cover the bar.
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    r
}

/// Release the reserved space. Safe to call for a window that never registered.
pub fn unregister(hwnd: HWND) {
    let mut abd = data(hwnd);
    // SAFETY: correctly sized APPBARDATA for our window.
    unsafe { SHAppBarMessage(ABM_REMOVE, &mut abd) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_a_strip_at_the_monitor_top() {
        let m = Rect {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        assert_eq!(
            requested_rect(m, 38),
            Rect {
                left: -1920,
                top: -200,
                right: 0,
                bottom: -162
            }
        );
    }
}
