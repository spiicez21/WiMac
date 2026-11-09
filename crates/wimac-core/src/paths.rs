//! Per-user WiMac data locations.

use std::io;
use std::path::PathBuf;

/// Folder name under the per-user application data directory.
pub const APP_DIR: &str = "WiMac";

/// Resolved WiMac directories. Nothing is created until a caller needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Root data directory, e.g. `%LOCALAPPDATA%\WiMac`.
    pub root: PathBuf,
}

impl Paths {
    /// Paths rooted at an explicit directory (tests, portable mode).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The default per-user location.
    pub fn user_default() -> io::Result<Self> {
        Ok(Self::at(local_app_data()?.join(APP_DIR)))
    }

    /// `config.toml`.
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// Directory holding rolling log files.
    pub fn log_dir(&self) -> PathBuf {
        self.root.join("logs")
    }
}

#[cfg(windows)]
fn local_app_data() -> io::Result<PathBuf> {
    wimac_platform::win::local_app_data().map_err(io::Error::other)
}

#[cfg(not(windows))]
fn local_app_data() -> io::Result<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no data directory"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_under_root() {
        let p = Paths::at("X:/data/WiMac");
        assert_eq!(p.config_file(), PathBuf::from("X:/data/WiMac/config.toml"));
        assert_eq!(p.log_dir(), PathBuf::from("X:/data/WiMac/logs"));
    }

    #[cfg(windows)]
    #[test]
    fn user_default_resolves_local_app_data() {
        let p = Paths::user_default().expect("known folder");
        assert!(p.root.is_absolute());
        assert!(p.root.ends_with(APP_DIR));
    }
}
