//! The real [`System`]: files, HKCU registry, Start-menu shortcut.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, IPersistFile,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegSetValueExW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink,
};
use windows_core::{HSTRING, Interface};

use crate::plan::{System, Value};

/// Files can stay locked briefly after WiMac exits: retry this many times.
const RETRIES: u32 = 20;
const RETRY_WAIT: Duration = Duration::from_millis(250);

fn retry<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    let mut last = None;
    for _ in 0..RETRIES {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(e),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(RETRY_WAIT);
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("retry failed")))
}

fn programs_folder() -> Result<PathBuf, String> {
    // SAFETY: on success the returned string is ours to free with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)
            .map_err(|e| format!("Start menu folder: {e}"))?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from).map_err(|e| e.to_string())
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Is there an Installed-apps entry for WiMac under HKCU?
pub fn uninstall_entry_exists() -> bool {
    use windows::Win32::System::Registry::{KEY_READ, RegOpenKeyExW};
    let mut key = HKEY::default();
    // SAFETY: read-only open of a fixed key; closed right after.
    unsafe {
        let ok = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(crate::plan::UNINSTALL_KEY),
            None,
            KEY_READ,
            &mut key,
        )
        .is_ok();
        if ok {
            let _ = RegCloseKey(key);
        }
        ok
    }
}

/// The real machine.
pub struct Win;

impl System for Win {
    fn stop_wimac(&mut self, dir: &Path) {
        let core = dir.join("wimac.exe");
        if core.is_file() {
            // `--quit` signals the running core (which stops the bar) and
            // returns; it is harmless when nothing is running.
            let _ = std::process::Command::new(&core).arg("--quit").status();
            // Give both processes a moment to release their files; copies and
            // deletes also retry.
            std::thread::sleep(Duration::from_millis(800));
        }
    }

    fn create_dir(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
    }

    fn copy(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        retry(|| std::fs::copy(from, to))
            .map(|_| ())
            .map_err(|e| format!("Couldn't copy {}: {e}", to.display()))
    }

    fn remove_dir(&mut self, dir: &Path) -> Result<(), String> {
        match retry(|| std::fs::remove_dir_all(dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Couldn't remove {}: {e}", dir.display()))
            }
            _ => Ok(()),
        }
    }

    fn create_shortcut(&mut self, name: &str, target: &Path) -> Result<(), String> {
        let lnk = programs_folder()?.join(name);
        // SAFETY: COM on this thread (S_FALSE if already initialised is fine);
        // the interfaces are used only within this call.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("Shortcut: {e}"))?;
            link.SetPath(&HSTRING::from(target.as_os_str()))
                .map_err(|e| e.to_string())?;
            if let Some(d) = target.parent() {
                link.SetWorkingDirectory(&HSTRING::from(d.as_os_str()))
                    .map_err(|e| e.to_string())?;
            }
            link.cast::<IPersistFile>()
                .and_then(|f| f.Save(&HSTRING::from(lnk.as_os_str()), true))
                .map_err(|e| format!("Couldn't save {}: {e}", lnk.display()))
        }
    }

    fn delete_shortcut(&mut self, name: &str) -> Result<(), String> {
        let lnk = programs_folder()?.join(name);
        match std::fs::remove_file(&lnk) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("Couldn't remove {}: {e}", lnk.display()))
            }
            _ => Ok(()),
        }
    }

    fn set_value(&mut self, key: &str, name: &str, value: &Value) -> Result<(), String> {
        let mut hkey = HKEY::default();
        // SAFETY: valid strings and out-pointer; the key is closed below.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
            .ok()
            .map_err(|e| format!("HKCU\\{key}: {e}"))?;
            let name_w = HSTRING::from(name);
            let result = match value {
                Value::Text(s) => {
                    let w = wide(s);
                    RegSetValueExW(hkey, &name_w, None, REG_SZ, Some(w.align_to::<u8>().1))
                }
                Value::Number(n) => {
                    RegSetValueExW(hkey, &name_w, None, REG_DWORD, Some(&n.to_le_bytes()))
                }
            };
            let _ = RegCloseKey(hkey);
            result.ok().map_err(|e| format!("HKCU\\{key}\\{name}: {e}"))
        }
    }

    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), String> {
        // SAFETY: valid strings; read/delete of our own value only.
        let r = unsafe {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name))
        };
        if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("HKCU\\{key}\\{name}: {r:?}"))
        }
    }

    fn delete_key(&mut self, key: &str) -> Result<(), String> {
        // SAFETY: valid string; deletes only WiMac's own Installed-apps key.
        let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
        if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("HKCU\\{key}: {r:?}"))
        }
    }
}
