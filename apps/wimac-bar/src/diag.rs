//! Settings → About → "Export diagnostics": gathers facts and writes the
//! diagnostics folder (see `wimac_core::diagnostics`) to the Desktop, then
//! opens it in Explorer. User-initiated only; nothing leaves the machine.

use std::path::{Path, PathBuf};

use wimac_core::diagnostics::{Facts, export};
use wimac_platform::DisplayProvider;
use wimac_platform::win::Win32DisplayProvider;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{HSTRING, w};

/// Read a string under HKLM\...\CurrentVersion (read-only).
fn os_value(name: &windows_core::PCWSTR) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: buffer and length describe valid writable memory; read-only query.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            *name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn windows_line() -> String {
    let product = os_value(&w!("ProductName")).unwrap_or_else(|| "Windows".into());
    let release = os_value(&w!("DisplayVersion")).unwrap_or_default();
    let build = os_value(&w!("CurrentBuild")).unwrap_or_else(|| "?".into());
    format!("{product} {release} (build {build})").replace("  ", " ")
}

fn desktop() -> Option<PathBuf> {
    // SAFETY: on success the returned string is ours to free with CoTaskMemFree.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Export diagnostics for the data folder holding `config_file`; returns the
/// new folder. Opens it in Explorer.
pub fn export_now(config_file: &Path) -> Result<PathBuf, String> {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    let displays = Win32DisplayProvider
        .displays()
        .unwrap_or_default()
        .iter()
        .map(|d| {
            format!(
                "{}x{} at {}%{}",
                d.bounds.right - d.bounds.left,
                d.bounds.bottom - d.bounds.top,
                d.dpi * 100 / 96,
                if d.is_primary { " (primary)" } else { "" }
            )
        })
        .collect();
    let facts = Facts {
        version: env!("CARGO_PKG_VERSION").into(),
        windows: windows_line(),
        displays,
        created: stamp.clone(),
    };
    let data = config_file.parent().ok_or("No data folder.")?;
    let parent = desktop().ok_or("Couldn't find the Desktop folder.")?;
    let dir = export(&parent, &stamp, &facts, config_file, &data.join("logs"))
        .map_err(|e| format!("Couldn't export diagnostics: {e}"))?;
    let path = HSTRING::from(dir.as_os_str());
    // SAFETY: static verb and a path string that outlive the call.
    let _ = unsafe { ShellExecuteW(None, w!("open"), &path, None, None, SW_SHOWNORMAL) };
    Ok(dir)
}
