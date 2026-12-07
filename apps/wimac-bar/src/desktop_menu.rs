//! Opt-in "WiMac widgets" entry in the desktop's right-click menu.
//!
//! Settings > Bar and widgets > "Widgets in the desktop right-click menu"
//! (`general.desktop_menu`, off by default). It writes one per-user verb:
//! `HKCU\Software\Classes\DesktopBackground\Shell\WiMacWidgets`, which runs
//! `wimac.exe --today`. Turning the option off removes the key, and so does
//! uninstall. No admin rights and no shell extension DLL are involved.
//!
//! Windows 11 shows classic verbs like this one under "Show more options"
//! (Shift+F10); only packaged apps can add to the compact menu.

use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};
use windows_core::HSTRING;

/// The verb's key under HKCU.
pub const KEY: &str = r"Software\Classes\DesktopBackground\Shell\WiMacWidgets";

/// Pure: the command line the verb runs.
pub fn command(core_exe: &str) -> String {
    format!("\"{core_exe}\" --today")
}

fn set(key: &str, name: Option<&str>, value: &str) -> bool {
    let mut hkey = HKEY::default();
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let name = name.map(HSTRING::from);
    // SAFETY: valid strings and out-pointer; the key is closed right after.
    unsafe {
        if RegCreateKeyExW(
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
        .is_err()
        {
            return false;
        }
        let bytes = std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
        let ok = match &name {
            Some(n) => RegSetValueExW(hkey, n, None, REG_SZ, Some(bytes)),
            None => RegSetValueExW(hkey, None, None, REG_SZ, Some(bytes)),
        }
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok
    }
}

/// Add or remove the menu entry to match `enabled`.
pub fn sync(enabled: bool) {
    if !enabled {
        // SAFETY: deletes only WiMac's own verb key; missing is fine.
        let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(KEY)) };
        return;
    }
    // wimac.exe sits next to this bar executable.
    let Some(core) = std::env::current_exe()
        .ok()
        .map(|p| p.with_file_name("wimac.exe"))
        .filter(|p| p.is_file())
    else {
        eprintln!("wimac-bar: desktop menu: wimac.exe not found next to the bar");
        return;
    };
    let core = core.display().to_string();
    let ok = set(KEY, Some("MUIVerb"), "WiMac widgets")
        && set(KEY, Some("Icon"), &format!("{core},0"))
        && set(&format!(r"{KEY}\command"), None, &command(&core));
    if !ok {
        eprintln!("wimac-bar: desktop menu: couldn't write the menu entry");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verb_runs_the_core_with_today() {
        assert_eq!(
            command(r"C:\Users\x\AppData\Local\Programs\WiMac\wimac.exe"),
            r#""C:\Users\x\AppData\Local\Programs\WiMac\wimac.exe" --today"#
        );
        assert!(KEY.starts_with(r"Software\Classes\"), "per-user only");
    }
}
