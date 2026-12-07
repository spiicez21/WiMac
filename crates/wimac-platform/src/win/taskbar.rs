//! Opt-in hiding of the Windows taskbar (ADR-015).
//!
//! Off by default. When the user turns on "Hide the Windows taskbar":
//! - the taskbar's auto-hide state is switched on so its screen space is
//!   released (maximised windows fill the screen), after the previous state
//!   is saved to a small file in WiMac's data folder;
//! - the taskbar windows (`Shell_TrayWnd`, `Shell_SecondaryTrayWnd`) are
//!   hidden, and hidden again whenever Explorer shows them (hover, Explorer
//!   restart), through an out-of-context show-event hook (no polling, no
//!   injection).
//!
//! [`restore`] undoes both and is idempotent: the bar calls it when the
//! option is turned off or the bar exits, and the core calls it at start-up,
//! whenever the bar exits or crashes, and when WiMac quits. If everything
//! fails, the taskbar's auto-hide setting is the only lasting change and is
//! restored by the next WiMac start (or by hand in Windows Settings).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, FindWindowExW, FindWindowW, GetClassNameW, IsWindowVisible, OBJID_WINDOW,
    SW_HIDE, SW_SHOWNA, ShowWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use windows::core::w;

/// Hidden right now (read by the event hook).
static HIDING: AtomicBool = AtomicBool::new(false);

/// Pure: is `class` a taskbar window class?
pub fn is_taskbar_class(class: &str) -> bool {
    class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
}

/// Pure: the saved-state file's contents for a previous auto-hide setting.
pub fn encode_state(autohide: bool) -> &'static str {
    if autohide {
        "autohide=1\n"
    } else {
        "autohide=0\n"
    }
}

/// Pure: parse the saved-state file; `None` if unrecognised.
pub fn decode_state(text: &str) -> Option<bool> {
    match text.trim() {
        "autohide=1" => Some(true),
        "autohide=0" => Some(false),
        _ => None,
    }
}

/// The saved-state file inside a WiMac data folder.
pub fn state_file(data_dir: &Path) -> PathBuf {
    data_dir.join("taskbar-state")
}

/// Every taskbar window: the primary one and one per extra display.
fn taskbar_windows() -> Vec<HWND> {
    let mut out = Vec::new();
    // SAFETY: plain window lookups with static class names.
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), None) {
            out.push(h);
        }
        let mut prev: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, prev, w!("Shell_SecondaryTrayWnd"), None) {
            out.push(h);
            prev = Some(h);
        }
    }
    out
}

fn appbar_state() -> Option<u32> {
    let tray = taskbar_windows().into_iter().next()?;
    let mut data = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: tray,
        ..Default::default()
    };
    // SAFETY: valid, sized struct; read-only query.
    Some(unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data) } as u32)
}

fn set_autohide(on: bool) {
    let Some(tray) = taskbar_windows().into_iter().next() else {
        return;
    };
    let mut data = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: tray,
        lParam: LPARAM(if on {
            (ABS_AUTOHIDE | ABS_ALWAYSONTOP) as isize
        } else {
            ABS_ALWAYSONTOP as isize
        }),
        ..Default::default()
    };
    // SAFETY: valid, sized struct for the taskbar's own window.
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut data) };
}

fn hide_windows() {
    for h in taskbar_windows() {
        // SAFETY: hiding a shell window; it stays alive and Explorer can show it again.
        let _ = unsafe { ShowWindow(h, SW_HIDE) };
    }
}

unsafe extern "system" fn on_show(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if !HIDING.load(Ordering::Relaxed) || id_object != OBJID_WINDOW.0 || hwnd.is_invalid() {
        return;
    }
    let mut buf = [0u16; 32];
    // SAFETY: valid buffer; a stale handle just returns 0.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if is_taskbar_class(&String::from_utf16_lossy(&buf[..n.min(buf.len())])) {
        // SAFETY: as in `hide_windows`.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

/// Keeps the taskbar hidden while alive; restores it when dropped.
/// Create and drop it on a thread that runs a message loop.
pub struct TaskbarHider {
    hook: HWINEVENTHOOK,
    state: PathBuf,
}

impl TaskbarHider {
    /// Hide the taskbar, saving the previous auto-hide state to `state` first
    /// (kept from an earlier run if a restore never happened).
    pub fn new(state: PathBuf) -> Self {
        if !state.exists() {
            let was = appbar_state().is_some_and(|s| s & ABS_AUTOHIDE != 0);
            let _ = std::fs::write(&state, encode_state(was));
        }
        set_autohide(true);
        HIDING.store(true, Ordering::Relaxed);
        hide_windows();
        // SAFETY: out-of-context hook delivered to this thread's message loop;
        // removed in Drop on the same thread.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(on_show),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        Self { hook, state }
    }
}

impl Drop for TaskbarHider {
    fn drop(&mut self) {
        HIDING.store(false, Ordering::Relaxed);
        if !self.hook.is_invalid() {
            // SAFETY: our own hook, installed on this thread.
            let _ = unsafe { UnhookWinEvent(self.hook) };
        }
        restore(&self.state);
    }
}

/// Show the taskbar again and put back the saved auto-hide setting. Safe to
/// call at any time, from any process: does nothing if WiMac never hid it.
pub fn restore(state: &Path) {
    HIDING.store(false, Ordering::Relaxed);
    if let Some(was) = std::fs::read_to_string(state)
        .ok()
        .and_then(|t| decode_state(&t))
    {
        set_autohide(was);
        let _ = std::fs::remove_file(state);
        for h in taskbar_windows() {
            // SAFETY: read-only visibility check, then showing a shell window
            // without activating it.
            unsafe {
                if !IsWindowVisible(h).as_bool() {
                    let _ = ShowWindow(h, SW_SHOWNA);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips() {
        assert_eq!(decode_state(encode_state(true)), Some(true));
        assert_eq!(decode_state(encode_state(false)), Some(false));
        assert_eq!(decode_state("garbage"), None);
        assert_eq!(decode_state(""), None);
    }

    #[test]
    fn only_taskbar_classes_match() {
        assert!(is_taskbar_class("Shell_TrayWnd"));
        assert!(is_taskbar_class("Shell_SecondaryTrayWnd"));
        assert!(!is_taskbar_class("Progman"));
        assert!(!is_taskbar_class("WiMacBar"));
    }

    #[test]
    fn restore_without_saved_state_does_nothing() {
        // No state file: must not touch the real taskbar.
        let missing =
            std::env::temp_dir().join(format!("wimac-no-taskbar-state-{}", std::process::id()));
        restore(&missing);
        assert!(!missing.exists());
    }
}
