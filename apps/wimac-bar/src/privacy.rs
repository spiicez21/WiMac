//! Microphone and camera in-use indicator for the island.
//!
//! Windows records per-user capability use under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\
//! ConsentStore\{microphone,webcam}`: one subkey per Store app, plus
//! `NonPackaged\<path with # for \>` for desktop apps, each with
//! `LastUsedTimeStart` / `LastUsedTimeStop` (FILETIME as QWORD). An app is
//! using the device while `Start > 0` and `Stop == 0`. This is the same data
//! Windows' own privacy indicator reads.
//!
//! Read-only. A worker thread waits on `RegNotifyChangeKeyValue`, so the
//! dots change as soon as Windows updates the record, with no polling.

use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_QWORD, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
use windows_core::{HSTRING, PWSTR};

/// Thread message: microphone/camera use may have changed.
pub const WM_APP_PRIVACY: u32 = WM_APP + 26;

const STORE: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";

/// Who is using what right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InUse {
    /// Apps using the microphone.
    pub mic: Vec<String>,
    /// Apps using the camera.
    pub cam: Vec<String>,
}

/// Pure: in use, from the two timestamps (absent = 0).
pub fn active(start: u64, stop: u64) -> bool {
    start > 0 && stop == 0
}

/// Pure: a readable app name from a consent-store key name: a Store app's
/// package family (`Microsoft.WindowsCamera_8wekyb3d8bbwe` → `WindowsCamera`)
/// or a desktop app's path with `#` for `\` (`C:#…#Discord.exe` → `Discord`).
pub fn app_name(key: &str, packaged: bool) -> String {
    if packaged {
        let family = key.split('_').next().unwrap_or(key);
        family.rsplit('.').next().unwrap_or(family).to_string()
    } else {
        let file = key.rsplit('#').next().unwrap_or(key);
        file.strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".EXE"))
            .unwrap_or(file)
            .to_string()
    }
}

fn qword(key: &str, name: &str) -> u64 {
    let mut v = 0u64;
    let mut len = 8u32;
    // SAFETY: valid 8-byte out-buffer; read-only query.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_QWORD,
            None,
            Some(&mut v as *mut u64 as *mut _),
            Some(&mut len),
        )
    };
    if ok.is_ok() { v } else { 0 }
}

/// Subkey names of `key` (empty when it doesn't exist).
fn subkeys(key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut h = HKEY::default();
    // SAFETY: read-only open; closed below.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            None,
            KEY_READ,
            &mut h,
        )
    }
    .is_err()
    {
        return out;
    }
    let mut i = 0u32;
    loop {
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        // SAFETY: valid buffer and length for the name; other outputs unused.
        let r = unsafe {
            RegEnumKeyExW(
                h,
                i,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if r.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..len as usize]));
        i += 1;
    }
    // SAFETY: our own key.
    let _ = unsafe { RegCloseKey(h) };
    out
}

fn using(capability: &str) -> Vec<String> {
    let base = format!(r"{STORE}\{capability}");
    let mut apps = Vec::new();
    for k in subkeys(&base) {
        if k == "NonPackaged" {
            continue;
        }
        let key = format!(r"{base}\{k}");
        if active(
            qword(&key, "LastUsedTimeStart"),
            qword(&key, "LastUsedTimeStop"),
        ) {
            apps.push(app_name(&k, true));
        }
    }
    let np = format!(r"{base}\NonPackaged");
    for k in subkeys(&np) {
        let key = format!(r"{np}\{k}");
        if active(
            qword(&key, "LastUsedTimeStart"),
            qword(&key, "LastUsedTimeStop"),
        ) {
            apps.push(app_name(&k, false));
        }
    }
    apps.sort();
    apps.dedup();
    apps
}

/// Windows' notification settings (Do Not Disturb lives here).
pub const NOTIFICATION_SETTINGS: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
/// Thread message: notification settings (Do Not Disturb) may have changed.
pub const WM_APP_DND: u32 = WM_APP + 28;

/// Is Windows' Do Not Disturb on? Reads `NOC_GLOBAL_SETTING_TOASTS_ENABLED`
/// (0 = banners off). Best effort: absent means off.
pub fn windows_dnd() -> bool {
    let mut v = 1u32;
    let mut len = 4u32;
    // SAFETY: valid 4-byte out-buffer; read-only query.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(NOTIFICATION_SETTINGS),
            &HSTRING::from("NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
            windows::Win32::System::Registry::RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    ok.is_ok() && v == 0
}

/// Read who is using the microphone and camera now.
pub fn read() -> InUse {
    InUse {
        mic: using("microphone"),
        cam: using("webcam"),
    }
}

/// Watches the consent store and posts [`WM_APP_PRIVACY`] on change.
pub struct Watcher {
    stop: HANDLE,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Start watching the consent store; changes are posted to `ui_thread`.
    pub fn start(ui_thread: u32) -> Option<Self> {
        Self::start_for(STORE, WM_APP_PRIVACY, ui_thread)
    }

    /// Watch any per-user key (and its subkeys); post `msg` on change.
    pub fn start_for(key: &'static str, msg: u32, ui_thread: u32) -> Option<Self> {
        // SAFETY: unnamed manual-reset event, closed in Drop.
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let raw = stop.0 as isize;
        let thread = std::thread::Builder::new()
            .name("wimac-regwatch".into())
            .spawn(move || watch(HANDLE(raw as *mut _), ui_thread, key, msg))
            .ok();
        Some(Self { stop, thread })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: our own event; the thread exits on it.
        let _ = unsafe { SetEvent(self.stop) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: closing our own handle after the thread is gone.
        let _ = unsafe { CloseHandle(self.stop) };
    }
}

fn watch(stop: HANDLE, ui: u32, key: &str, msg: u32) {
    let mut hkey = HKEY::default();
    // SAFETY: read/notify access to a per-user key; closed below.
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(key),
            None,
            KEY_READ | KEY_NOTIFY,
            &mut hkey,
        )
    }
    .is_err()
    {
        return;
    }
    // SAFETY: auto-reset event for change notifications, closed below.
    let Ok(changed) = (unsafe { CreateEventW(None, false, false, None) }) else {
        // SAFETY: our own key.
        let _ = unsafe { RegCloseKey(hkey) };
        return;
    };
    loop {
        // SAFETY: re-arm an asynchronous notification on our open key.
        let armed = unsafe {
            RegNotifyChangeKeyValue(
                hkey,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                Some(changed),
                true,
            )
        };
        if armed.is_err() {
            break;
        }
        // SAFETY: waiting on two live event handles.
        let r = unsafe { WaitForMultipleObjects(&[stop, changed], false, INFINITE) };
        if r.0 != WAIT_OBJECT_0.0 + 1 {
            break;
        }
        // SAFETY: plain message to the UI thread.
        let _ = unsafe { PostThreadMessageW(ui, msg, WPARAM(0), LPARAM(0)) };
    }
    // SAFETY: our own handles.
    unsafe {
        let _ = CloseHandle(changed);
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_use_only_between_start_and_stop() {
        assert!(active(133_000_000_000_000_000, 0));
        assert!(
            !active(133_000_000_000_000_000, 133_000_000_000_000_100),
            "stopped"
        );
        assert!(!active(0, 0), "never used");
    }

    #[test]
    fn readable_app_names() {
        assert_eq!(
            app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe", true),
            "WindowsCamera"
        );
        assert_eq!(
            app_name(
                r"C:#Users#x#AppData#Local#Discord#app-1.0#Discord.exe",
                false
            ),
            "Discord"
        );
        assert_eq!(app_name("zoom", false), "zoom");
    }

    #[test]
    fn reading_the_store_never_fails() {
        // Whatever this machine has recorded, reading must not panic.
        let _ = read();
    }
}
