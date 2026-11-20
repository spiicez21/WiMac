//! Which apps are running, for the dock's indicators.
//!
//! Top-level app windows are enumerated with `EnumWindows` and mapped to
//! their executable. Changes arrive through an out-of-context
//! `SetWinEventHook` (no injection): the hook only posts
//! [`WM_APP_WINDOWS`] to the UI thread, which debounces and re-enumerates.
//!
//! Store (UWP) apps are hosted by `ApplicationFrameHost.exe`; their windows
//! are identified by AppUserModelID as `shell:AppsFolder\\<id>` paths.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
    EVENT_OBJECT_UNCLOAKED, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetWindow,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    OBJID_WINDOW, PostMessageW, PostThreadMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_CLOSE, WS_EX_TOOLWINDOW,
};
use windows_core::BOOL;

/// Thread message: the set of top-level windows may have changed.
pub const WM_APP_WINDOWS: u32 = WM_APP + 8;

/// A running app and one of its windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Executable path.
    pub path: String,
    /// A top-level window of the app (as an integer handle).
    pub window: isize,
}

/// Pure: case-insensitive path key.
pub fn path_key(p: &str) -> String {
    p.trim().replace('/', "\\").to_lowercase()
}

/// Shell windows that are not apps.
const SKIP_CLASSES: [&str; 4] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
];
/// Host process of Store (UWP) app windows; such windows are identified by
/// their AppUserModelID instead of the executable.
const FRAME_HOST: &str = "applicationframehost.exe";

/// The AppUserModelID of a window, if it declares one (documented
/// `SHGetPropertyStoreForWindow` + `PKEY_AppUserModel_ID`).
fn window_aumid(hwnd: HWND) -> Option<String> {
    // SAFETY: read-only property store of a window; the string from
    // PropVariantToStringAlloc is freed exactly once.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let p = PropVariantToStringAlloc(&value).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

fn is_app_window(hwnd: HWND) -> bool {
    // SAFETY: every call only reads properties of a window handle supplied by
    // EnumWindows; a window destroyed meanwhile simply fails the checks.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return false;
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n.min(class.len())]);
        !SKIP_CLASSES.contains(&class.as_str())
    }
}

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<RunningApp>` passed by `running_apps`,
    // exclusively borrowed for the synchronous enumeration.
    let out = unsafe { &mut *(data.0 as *mut Vec<RunningApp>) };
    if is_app_window(hwnd) {
        let mut pid = 0u32;
        // SAFETY: valid out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != std::process::id()
            && let Some(path) = crate::audio::process_path(pid)
        {
            let exe = path.rsplit('\\').next().unwrap_or("").to_lowercase();
            let path = if exe == FRAME_HOST {
                // Store app: launchable through the Apps folder by its id.
                window_aumid(hwnd).map(|id| format!("{}{id}", crate::apps_index::APPS_FOLDER))
            } else {
                Some(path)
            };
            if let Some(path) = path {
                out.push(RunningApp {
                    path,
                    window: hwnd.0 as isize,
                });
            }
        }
    }
    true.into()
}

/// Running apps, one entry per executable, in window Z-order.
pub fn running_apps() -> Vec<RunningApp> {
    let mut out: Vec<RunningApp> = Vec::new();
    // SAFETY: the callback only dereferences `out` during this synchronous call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut out as *mut _ as isize)) };
    let mut seen = std::collections::HashSet::new();
    out.retain(|a| seen.insert(path_key(&a.path)));
    out
}

/// Ask every app window of `path` to close, like clicking its × button
/// (WM_CLOSE). Apps can still prompt to save; nothing is force-killed.
pub fn close_app(path: &str) {
    let key = path_key(path);
    let mut all: Vec<RunningApp> = Vec::new();
    // SAFETY: the callback only dereferences `all` during this synchronous call.
    let _ = unsafe { EnumWindows(Some(collect_all), LPARAM(&mut all as *mut _ as isize)) };
    for app in all.iter().filter(|a| path_key(&a.path) == key) {
        // SAFETY: posting WM_CLOSE to a top-level window; harmless if it closed.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(app.window as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

unsafe extern "system" fn collect_all(hwnd: HWND, data: LPARAM) -> BOOL {
    // Same filter as `collect`, without merging per executable.
    // SAFETY: forwarded unchanged to `collect`, which documents its contract.
    unsafe { collect(hwnd, data) }
}

/// Bring an app's window to the front, restoring it if minimised.
pub fn activate(window: isize) {
    let hwnd = HWND(window as *mut _);
    // SAFETY: plain window-management calls on a handle that may have closed
    // meanwhile, in which case they fail harmlessly. Our process has just
    // received the click, which permits SetForegroundWindow.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// UI thread to notify from the WinEvent callback (set once at start).
static UI_THREAD: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only whole windows matter, not their child objects (carets, menus…).
    if id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    let tid = UI_THREAD.load(Ordering::Acquire);
    if tid != 0 {
        // SAFETY: plain message to our UI thread.
        let _ = unsafe { PostThreadMessageW(tid, WM_APP_WINDOWS, WPARAM(0), LPARAM(0)) };
    }
}

/// Window show/hide/destroy/cloak subscriptions. Dropping unhooks them.
pub struct WindowWatch {
    hooks: Vec<HWINEVENTHOOK>,
}

impl WindowWatch {
    /// Subscribe; notifications go to `ui_thread` as [`WM_APP_WINDOWS`].
    /// Must be called on a thread with a message loop.
    pub fn start(ui_thread: u32) -> Self {
        UI_THREAD.store(ui_thread, Ordering::Release);
        let ranges = [
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
        ];
        let hooks = ranges
            .iter()
            .filter_map(|&(min, max)| {
                // SAFETY: out-of-context hook (no DLL injection), callback is a
                // static fn that only posts a message; unhooked in Drop.
                let h = unsafe {
                    SetWinEventHook(
                        min,
                        max,
                        None,
                        Some(on_event),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                (!h.is_invalid()).then_some(h)
            })
            .collect();
        let _ = EVENT_OBJECT_SHOW; // covered by the DESTROY..=HIDE range
        Self { hooks }
    }
}

impl Drop for WindowWatch {
    fn drop(&mut self) {
        for h in self.hooks.drain(..) {
            // SAFETY: hooks we installed, removed once.
            let _ = unsafe { UnhookWinEvent(h) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_keys_ignore_case_and_separators() {
        assert_eq!(
            path_key(r"C:\Windows\Explorer.EXE"),
            path_key("c:/windows/explorer.exe")
        );
    }

    #[test]
    fn live_enumeration_does_not_panic() {
        let apps = running_apps();
        let keys: std::collections::HashSet<_> = apps.iter().map(|a| path_key(&a.path)).collect();
        assert_eq!(keys.len(), apps.len(), "one entry per executable");
    }
}

#[cfg(test)]
mod live_store_probe {
    #[test]
    #[ignore = "diagnostic: prints running apps"]
    fn print_running_apps() {
        for a in super::running_apps() {
            eprintln!("RUNNING {}", a.path);
        }
    }
}
