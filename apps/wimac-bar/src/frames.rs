//! Display-synced animation frames.
//!
//! Instead of a fixed 16 ms timer (60 Hz, drifting against the display),
//! one pacer thread waits for the compositor's frame clock and posts
//! [`WM_APP_FRAME`] to every window that is animating, once per display
//! refresh (60, 120, 144 Hz...). Windows ask for frames with [`request`],
//! acknowledge each with [`ack`] (so frames never pile up when the UI thread
//! is busy) and stop with [`release`]. With nothing animating the thread
//! sleeps on a condition variable: no work at idle.
//!
//! The clock is `DCompositionWaitForCompositorClock` (Windows 11), loaded
//! at run time so WiMac still starts where it is missing, with `DwmFlush`
//! as the fallback.

use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows_core::{s, w};

/// Window message: draw the next animation frame. Call [`ack`] first.
pub const WM_APP_FRAME: u32 = WM_APP + 29;

/// Animating windows and whether a frame is already queued for each.
struct Pacer {
    windows: Mutex<Vec<(isize, bool)>>,
    wake: Condvar,
}

fn pacer() -> &'static Pacer {
    static P: OnceLock<Pacer> = OnceLock::new();
    static STARTED: Once = Once::new();
    let p = P.get_or_init(|| Pacer {
        windows: Mutex::new(Vec::new()),
        wake: Condvar::new(),
    });
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("wimac-frames".into())
            .spawn(move || run(p));
    });
    p
}

/// Pure: add `w` to the animating set (no duplicates).
pub fn add(list: &mut Vec<(isize, bool)>, w: isize) {
    if !list.iter().any(|(x, _)| *x == w) {
        list.push((w, false));
    }
}

/// Start sending frames to `hwnd`.
pub fn request(hwnd: HWND) {
    let p = pacer();
    if let Ok(mut l) = p.windows.lock() {
        add(&mut l, hwnd.0 as isize);
    }
    p.wake.notify_one();
}

/// The frame for `hwnd` arrived: allow the next one to be queued.
pub fn ack(hwnd: HWND) {
    if let Ok(mut l) = pacer().windows.lock()
        && let Some(e) = l.iter_mut().find(|(x, _)| *x == hwnd.0 as isize)
    {
        e.1 = false;
    }
}

/// Stop sending frames to `hwnd`.
pub fn release(hwnd: HWND) {
    if let Ok(mut l) = pacer().windows.lock() {
        l.retain(|(x, _)| *x != hwnd.0 as isize);
    }
}

type WaitClock = unsafe extern "system" fn(u32, *const HANDLE, u32) -> u32;

fn compositor_clock() -> Option<WaitClock> {
    static F: OnceLock<Option<WaitClock>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: dcomp.dll is a system library; the export, when present,
        // has exactly this signature (dcomp.h). The module stays loaded.
        unsafe {
            let m = LoadLibraryW(w!("dcomp.dll")).ok()?;
            let f = GetProcAddress(m, s!("DCompositionWaitForCompositorClock"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                WaitClock,
            >(f))
        }
    })
}

/// Block until the next composition frame.
fn wait_for_frame() {
    if let Some(wait) = compositor_clock() {
        // SAFETY: no handles; 100 ms timeout so a stopped clock can't hang us.
        unsafe { wait(0, std::ptr::null(), 100) };
        return;
    }
    // SAFETY: no preconditions; returns after the next DWM frame.
    if unsafe { DwmFlush() }.is_err() {
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn run(p: &'static Pacer) {
    loop {
        {
            let Ok(mut l) = p.windows.lock() else { return };
            while l.is_empty() {
                l = match p.wake.wait(l) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        }
        wait_for_frame();
        let Ok(mut l) = p.windows.lock() else { return };
        for (w, pending) in l.iter_mut() {
            if !*pending {
                *pending = true;
                // SAFETY: posting to a window handle; a closed window just
                // makes the post fail.
                let _ = unsafe {
                    PostMessageW(Some(HWND(*w as *mut _)), WM_APP_FRAME, WPARAM(0), LPARAM(0))
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_tracked_once() {
        let mut l = Vec::new();
        add(&mut l, 1);
        add(&mut l, 1);
        add(&mut l, 2);
        assert_eq!(l, vec![(1, false), (2, false)]);
    }

    #[test]
    fn a_frame_clock_is_available() {
        // Windows 11 has the compositor clock; either way waiting must return.
        wait_for_frame();
    }
}
