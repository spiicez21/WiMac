//! Windows virtual desktops in the bar (M6 slice 1, see `docs/M6_PLAN.md`).
//!
//! Reading: the per-user registry key Explorer keeps for virtual desktops
//! (`VirtualDesktopIDs`, `CurrentVirtualDesktop`, `Desktops\{id}\Name`),
//! read-only. A worker thread waits on `RegNotifyChangeKeyValue`, so changes
//! arrive as events with no polling.
//!
//! Switching: the documented keyboard shortcuts (Win+Ctrl+Left/Right, and
//! Win+Ctrl+D for a new desktop) sent with `SendInput`. The undocumented
//! virtual-desktop COM interfaces are deliberately not used: they change
//! between Windows builds.

use std::cell::RefCell;
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET,
    REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey, RegGetValueW,
    RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_D, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LWIN,
    VK_RIGHT, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_APP};
use windows_core::{HSTRING, w};

/// Thread message: the desktop list or current desktop changed.
pub const WM_APP_DESKTOPS: u32 = WM_APP + 21;
/// Thread message: switch to desktop `wParam` (`NEW_DESKTOP` creates one).
pub const WM_APP_DESKTOP_GO: u32 = WM_APP + 22;
/// `wParam` of [`WM_APP_DESKTOP_GO`] that creates a desktop.
pub const NEW_DESKTOP: usize = usize::MAX;

const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";

/// Virtual desktops as the bar shows them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Desktops {
    /// Display name per desktop ("Desktop 2" when not renamed).
    pub names: Vec<String>,
    /// Index of the current desktop.
    pub current: usize,
    /// Registry IDs, in the same order (for matching windows to desktops).
    pub ids: Vec<[u8; 16]>,
}

/// Pure: split `VirtualDesktopIDs` into 16-byte desktop IDs (a trailing
/// partial ID is ignored).
pub fn parse_ids(bytes: &[u8]) -> Vec<[u8; 16]> {
    bytes.as_chunks::<16>().0.to_vec()
}

/// Pure: index of `current` in `ids` (0 if it isn't listed).
pub fn current_index(ids: &[[u8; 16]], current: &[u8]) -> usize {
    ids.iter()
        .position(|id| id.as_slice() == current)
        .unwrap_or(0)
}

/// Pure: registry key name for an ID: `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`,
/// with the first three groups little-endian, as Windows stores GUIDs.
pub fn guid_string(id: &[u8; 16]) -> String {
    format!(
        "{{{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        id[3],
        id[2],
        id[1],
        id[0],
        id[5],
        id[4],
        id[7],
        id[6],
        id[8],
        id[9],
        id[10],
        id[11],
        id[12],
        id[13],
        id[14],
        id[15]
    )
}

/// Pure: arrow presses to go from desktop `from` to `to`: (right?, count).
pub fn switch_plan(from: usize, to: usize) -> (bool, usize) {
    (to > from, from.abs_diff(to))
}

/// Pure: show the indicator for this many desktops under `mode`?
pub fn visible(count: usize, mode: wimac_config::Workspaces) -> bool {
    match mode {
        wimac_config::Workspaces::Auto => count > 1,
        wimac_config::Workspaces::Always => count >= 1,
        wimac_config::Workspaces::Never => false,
    }
}

fn read_binary(subkey: &str, name: &str) -> Option<Vec<u8>> {
    let (k, n) = (HSTRING::from(subkey), HSTRING::from(name));
    let mut len = 0u32;
    // SAFETY: size query with valid pointers, then a read into a buffer of that size.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &k,
            &n,
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut len),
        )
        .ok()
        .ok()?;
        let mut buf = vec![0u8; len as usize];
        RegGetValueW(
            HKEY_CURRENT_USER,
            &k,
            &n,
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .ok()
        .ok()?;
        buf.truncate(len as usize);
        Some(buf)
    }
}

fn read_name(id: &[u8; 16]) -> Option<String> {
    let k = HSTRING::from(format!(r"{KEY}\Desktops\{}", guid_string(id)));
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: valid buffer and length; read-only query.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &k,
            w!("Name"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .ok()
        .ok()?;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    (!s.trim().is_empty()).then_some(s)
}

/// Read the current desktops (`None` if Windows hasn't created the key yet,
/// which happens before the first extra desktop is ever made).
pub fn read() -> Option<Desktops> {
    let ids = parse_ids(&read_binary(KEY, "VirtualDesktopIDs")?);
    if ids.is_empty() {
        return None;
    }
    let current = read_binary(KEY, "CurrentVirtualDesktop")
        .map(|c| current_index(&ids, &c))
        .unwrap_or(0);
    let names = ids
        .iter()
        .enumerate()
        .map(|(i, id)| read_name(id).unwrap_or_else(|| format!("Desktop {}", i + 1)))
        .collect();
    Some(Desktops {
        names,
        current,
        ids,
    })
}

thread_local! {
    /// Latest desktops, refreshed on change (UI thread only).
    static CACHE: RefCell<Option<Desktops>> = const { RefCell::new(None) };
}

/// Re-read the registry into the cache.
pub fn refresh() {
    let d = read();
    CACHE.with(|c| *c.borrow_mut() = d);
}

/// The cached desktops.
pub fn snapshot() -> Option<Desktops> {
    CACHE.with(|c| c.borrow().clone())
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let mut flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    if vk == VK_LEFT || vk == VK_RIGHT {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

/// Send Win+Ctrl+`vk` `times` times. Alt is released first, because the
/// Win+Alt+PageUp/PageDown shortcuts arrive with Alt still held.
fn chord(vk: VIRTUAL_KEY, times: usize) -> Result<(), String> {
    if times == 0 {
        return Ok(());
    }
    let mut inputs = vec![key(VK_LMENU, true), key(VK_RMENU, true)];
    inputs.push(key(VK_LWIN, false));
    inputs.push(key(VK_LCONTROL, false));
    for _ in 0..times {
        inputs.push(key(vk, false));
        inputs.push(key(vk, true));
    }
    inputs.push(key(VK_LCONTROL, true));
    inputs.push(key(VK_LWIN, true));
    // SAFETY: a valid slice of fully initialised INPUT structs.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        // UIPI blocks input to an elevated foreground window.
        Err("Couldn't switch desktops: an app running as administrator is in front.".into())
    }
}

/// Switch to desktop `to` (or create one with [`NEW_DESKTOP`]).
pub fn go(to: usize) -> Result<(), String> {
    if to == NEW_DESKTOP {
        return chord(VK_D, 1);
    }
    let Some(d) = snapshot().or_else(read) else {
        return Ok(());
    };
    let to = to.min(d.names.len().saturating_sub(1));
    let (right, n) = switch_plan(d.current, to);
    if n > 1 {
        // Each press would play its own slide; jump without them.
        return without_animation(|| chord(if right { VK_RIGHT } else { VK_LEFT }, n));
    }
    chord(if right { VK_RIGHT } else { VK_LEFT }, n)
}

/// Run `f` with Windows' client-area animations turned off for this session
/// only (not written to the user profile), then turn them back on once the
/// desktop switches have been processed. Does nothing extra when animations
/// are already off.
fn without_animation(f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SPI_SETCLIENTAREAANIMATION, SPIF_SENDCHANGE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut on = windows_core::BOOL(0);
    // SAFETY: valid out-pointer for a BOOL query.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if read.is_err() || !on.as_bool() {
        return f();
    }
    let set = |value: bool| {
        // SAFETY: for this setting, pvParam carries the BOOL value itself.
        // No SPIF_UPDATEINIFILE: the change is never saved to the profile.
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_SETCLIENTAREAANIMATION,
                0,
                Some(value as usize as *mut _),
                SPIF_SENDCHANGE,
            )
        };
    };
    set(false);
    let result = f();
    // Switches are processed asynchronously by Explorer: restore a moment later.
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(600));
        set(true);
    });
    result
}

/// Step to the previous (-1) or next (+1) desktop, if there is one.
pub fn step(delta: isize) -> Result<(), String> {
    let Some(d) = snapshot().or_else(read) else {
        return Ok(());
    };
    let to = d.current as isize + delta;
    if to < 0 || to as usize >= d.names.len() {
        return Ok(());
    }
    go(to as usize)
}

/// Watches the registry key and posts [`WM_APP_DESKTOPS`] on change.
pub struct Watcher {
    stop: HANDLE,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Start watching; changes are posted to `ui_thread`.
    pub fn start(ui_thread: u32) -> Option<Self> {
        // SAFETY: unnamed manual-reset event, closed in Drop.
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let stop_raw = stop.0 as isize;
        let thread = std::thread::Builder::new()
            .name("wimac-desktops".into())
            .spawn(move || watch(HANDLE(stop_raw as *mut _), ui_thread))
            .ok();
        Some(Self { stop, thread })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // SAFETY: our own event; the thread exits on it, then it's closed.
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: closing our own handle after the thread is gone.
        let _ = unsafe { CloseHandle(self.stop) };
    }
}

fn watch(stop: HANDLE, ui: u32) {
    let mut hkey = HKEY::default();
    // The key may not exist until a second desktop is made; watch its parent
    // then, which also sees the key's creation.
    let parent = r"Software\Microsoft\Windows\CurrentVersion\Explorer";
    // SAFETY: read/notify access to a per-user key; closed below.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            None,
            KEY_READ | KEY_NOTIFY,
            &mut hkey,
        )
        .is_ok()
            || RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(parent),
                None,
                KEY_READ | KEY_NOTIFY,
                &mut hkey,
            )
            .is_ok()
    };
    if !opened {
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
            break; // stop requested or wait failed
        }
        // SAFETY: plain message to the UI thread.
        let _ = unsafe { PostThreadMessageW(ui, WM_APP_DESKTOPS, WPARAM(0), LPARAM(0)) };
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

    fn id(b: u8) -> [u8; 16] {
        [b; 16]
    }

    #[test]
    fn ids_parse_and_ignore_partial_tail() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&id(1));
        bytes.extend_from_slice(&id(2));
        bytes.extend_from_slice(&[9, 9, 9]);
        assert_eq!(parse_ids(&bytes), vec![id(1), id(2)]);
        assert!(parse_ids(&[]).is_empty());
    }

    #[test]
    fn current_desktop_is_found_or_defaults_to_first() {
        let ids = [id(1), id(2), id(3)];
        assert_eq!(current_index(&ids, &id(3)), 2);
        assert_eq!(current_index(&ids, &id(7)), 0);
        assert_eq!(current_index(&ids, &[]), 0);
    }

    #[test]
    fn guid_formats_like_the_registry() {
        // Bytes of the registry value seen on the dev machine.
        let raw = [
            0x20, 0x95, 0x8A, 0x6C, 0x91, 0xDE, 0x52, 0x49, 0xAF, 0x2D, 0x92, 0x4C, 0x6B, 0xF7,
            0xF7, 0x2D,
        ];
        assert_eq!(guid_string(&raw), "{6C8A9520-DE91-4952-AF2D-924C6BF7F72D}");
    }

    #[test]
    fn switch_plan_counts_presses_and_direction() {
        assert_eq!(switch_plan(0, 2), (true, 2));
        assert_eq!(switch_plan(3, 1), (false, 2));
        assert_eq!(switch_plan(1, 1), (false, 0));
    }

    #[test]
    fn indicator_visibility_follows_the_setting() {
        use wimac_config::Workspaces::*;
        assert!(!visible(1, Auto) && visible(2, Auto));
        assert!(visible(1, Always) && !visible(0, Always));
        assert!(!visible(5, Never));
    }
}
