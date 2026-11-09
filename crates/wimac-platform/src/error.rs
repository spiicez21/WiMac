//! Error type for platform operations.

use std::fmt;

/// Errors returned by platform integration code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    /// A Windows API call failed.
    Api {
        /// Name of the failing API.
        api: &'static str,
        /// HRESULT or Win32 error code, if known (0 when unavailable).
        code: i32,
    },
    /// The OS reported no displays.
    NoDisplays,
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api { api, code } => write!(f, "{api} failed (0x{code:08X})"),
            Self::NoDisplays => f.write_str("no displays reported by the OS"),
        }
    }
}

impl std::error::Error for PlatformError {}
