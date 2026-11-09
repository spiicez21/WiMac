//! Known-folder lookup via `SHGetKnownFolderPath`.

use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::PlatformError;

/// The current user's `%LOCALAPPDATA%` directory, resolved by the shell rather
/// than from environment variables (which can be missing or overridden).
pub fn local_app_data() -> Result<PathBuf, PlatformError> {
    // SAFETY: valid GUID reference, no token (current user); on success the
    // returned buffer is owned by us and freed below exactly once.
    unsafe {
        let p =
            SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).map_err(|e| {
                PlatformError::Api {
                    api: "SHGetKnownFolderPath",
                    code: e.code().0,
                }
            })?;
        let path = p.to_string().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as *const _));
        path.map_err(|_| PlatformError::Api {
            api: "SHGetKnownFolderPath",
            code: 0,
        })
    }
}
