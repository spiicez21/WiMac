//! What installing and uninstalling do, as steps against [`System`], so the
//! order and contents are tested without touching the real machine.
//!
//! Everything is per user (no admin): files under
//! `%LOCALAPPDATA%\Programs\WiMac`, a Start-menu shortcut, an
//! "Apps > Installed apps" entry under HKCU, and, only when chosen, a value in
//! HKCU's Run key. Uninstall removes exactly these, and the user's settings
//! and logs only when asked.

use std::path::{Path, PathBuf};

/// Program files that make up an install, copied from next to the setup.
pub const FILES: [&str; 4] = [
    "wimac.exe",
    "wimac-bar.exe",
    "wimac-setup.exe",
    // Sample module, off until listed in config.toml (docs/MODULES.md).
    "wimac-pomodoro.exe",
];
/// HKCU subkey of the Installed-apps entry.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\WiMac";
/// HKCU subkey holding start-at-login values.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name in [`RUN_KEY`].
pub const RUN_VALUE: &str = "WiMac";
/// HKCU subkey of the optional desktop right-click entry (written by the bar).
pub const DESKTOP_MENU_KEY: &str = r"Software\Classes\DesktopBackground\Shell\WiMacWidgets";
/// Start-menu shortcut file name.
pub const SHORTCUT: &str = "WiMac.lnk";

/// A registry value to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// REG_SZ.
    Text(String),
    /// REG_DWORD.
    Number(u32),
}

/// The machine operations setup needs. Implemented for real in `win.rs`.
pub trait System {
    /// Ask a running WiMac to quit and wait for it.
    fn stop_wimac(&mut self, dir: &Path);
    /// Create `dir` and parents.
    fn create_dir(&mut self, dir: &Path) -> Result<(), String>;
    /// Copy one file (overwriting).
    fn copy(&mut self, from: &Path, to: &Path) -> Result<(), String>;
    /// Remove a directory tree; missing is fine.
    fn remove_dir(&mut self, dir: &Path) -> Result<(), String>;
    /// Create a Start-menu shortcut to `target`.
    fn create_shortcut(&mut self, name: &str, target: &Path) -> Result<(), String>;
    /// Delete a Start-menu shortcut; missing is fine.
    fn delete_shortcut(&mut self, name: &str) -> Result<(), String>;
    /// Write HKCU `key` `name` = `value`.
    fn set_value(&mut self, key: &str, name: &str, value: &Value) -> Result<(), String>;
    /// Delete HKCU `key` `name`; missing is fine.
    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), String>;
    /// Delete HKCU `key` and its values; missing is fine.
    fn delete_key(&mut self, key: &str) -> Result<(), String>;
}

/// Install choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOptions {
    /// Folder that holds the files to install (next to the setup).
    pub source: PathBuf,
    /// Install folder.
    pub dir: PathBuf,
    /// Add WiMac to HKCU Run.
    pub start_at_login: bool,
    /// Version shown in Installed apps.
    pub version: String,
}

/// Pure: the command line stored in the Run key.
pub fn run_command(dir: &Path) -> String {
    format!("\"{}\"", dir.join("wimac.exe").display())
}

/// Pure: values of the Installed-apps entry.
pub fn uninstall_values(dir: &Path, version: &str) -> Vec<(&'static str, Value)> {
    let setup = dir.join("wimac-setup.exe");
    vec![
        ("DisplayName", Value::Text("WiMac".into())),
        ("DisplayVersion", Value::Text(version.into())),
        ("Publisher", Value::Text("WiMac contributors".into())),
        ("InstallLocation", Value::Text(dir.display().to_string())),
        (
            "DisplayIcon",
            Value::Text(dir.join("wimac-bar.exe").display().to_string()),
        ),
        (
            "UninstallString",
            Value::Text(format!("\"{}\" --uninstall", setup.display())),
        ),
        (
            "QuietUninstallString",
            Value::Text(format!("\"{}\" --uninstall --silent", setup.display())),
        ),
        ("NoModify", Value::Number(1)),
        ("NoRepair", Value::Number(1)),
    ]
}

/// Install (or upgrade in place). Stops a running WiMac first.
pub fn install(sys: &mut impl System, o: &InstallOptions) -> Result<(), String> {
    for f in FILES {
        if !o.source.join(f).is_file() {
            return Err(format!("{f} is missing next to the setup."));
        }
    }
    sys.stop_wimac(&o.dir);
    sys.create_dir(&o.dir)?;
    for f in FILES {
        // Running the installed setup again (upgrade from the install folder):
        // the file is already in place.
        if o.source.join(f) != o.dir.join(f) {
            sys.copy(&o.source.join(f), &o.dir.join(f))?;
        }
    }
    sys.create_shortcut(SHORTCUT, &o.dir.join("wimac.exe"))?;
    for (name, value) in uninstall_values(&o.dir, &o.version) {
        sys.set_value(UNINSTALL_KEY, name, &value)?;
    }
    if o.start_at_login {
        sys.set_value(RUN_KEY, RUN_VALUE, &Value::Text(run_command(&o.dir)))?;
    } else {
        sys.delete_value(RUN_KEY, RUN_VALUE)?;
    }
    Ok(())
}

/// Uninstall. `data` is the settings-and-logs folder, removed only when
/// `remove_data`. Keeps going after a failure and reports the first one, so
/// a locked file doesn't leave the registry entries behind.
pub fn uninstall(sys: &mut impl System, dir: &Path, data: Option<&Path>) -> Result<(), String> {
    sys.stop_wimac(dir);
    let results = [
        sys.delete_value(RUN_KEY, RUN_VALUE),
        sys.delete_key(DESKTOP_MENU_KEY),
        sys.delete_shortcut(SHORTCUT),
        sys.remove_dir(dir),
        data.map_or(Ok(()), |d| sys.remove_dir(d)),
        sys.delete_key(UNINSTALL_KEY),
    ];
    results
        .into_iter()
        .collect::<Result<Vec<()>, String>>()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records every operation; can be told to fail one.
    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        fail: Option<&'static str>,
    }

    impl Fake {
        fn op(&mut self, s: String) -> Result<(), String> {
            let failing = self.fail.is_some_and(|f| s.starts_with(f));
            self.log.push(s);
            if failing {
                Err("locked".into())
            } else {
                Ok(())
            }
        }
    }

    impl System for Fake {
        fn stop_wimac(&mut self, _: &Path) {
            self.log.push("stop".into());
        }
        fn create_dir(&mut self, d: &Path) -> Result<(), String> {
            self.op(format!("mkdir {}", d.display()))
        }
        fn copy(&mut self, _: &Path, to: &Path) -> Result<(), String> {
            self.op(format!(
                "copy {}",
                to.file_name().unwrap_or_default().to_string_lossy()
            ))
        }
        fn remove_dir(&mut self, d: &Path) -> Result<(), String> {
            self.op(format!("rmdir {}", d.display()))
        }
        fn create_shortcut(&mut self, n: &str, _: &Path) -> Result<(), String> {
            self.op(format!("lnk+ {n}"))
        }
        fn delete_shortcut(&mut self, n: &str) -> Result<(), String> {
            self.op(format!("lnk- {n}"))
        }
        fn set_value(&mut self, k: &str, n: &str, _: &Value) -> Result<(), String> {
            self.op(format!("set {k}\\{n}"))
        }
        fn delete_value(&mut self, k: &str, n: &str) -> Result<(), String> {
            self.op(format!("del {k}\\{n}"))
        }
        fn delete_key(&mut self, k: &str) -> Result<(), String> {
            self.op(format!("delkey {k}"))
        }
    }

    fn source_with_files(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wimac-setup-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).expect("dir");
        for f in FILES {
            std::fs::write(d.join(f), b"x").expect("file");
        }
        d
    }

    fn opts(source: PathBuf, login: bool) -> InstallOptions {
        InstallOptions {
            source,
            dir: PathBuf::from("X:/Programs/WiMac"),
            start_at_login: login,
            version: "0.0.1".into(),
        }
    }

    #[test]
    fn install_stops_wimac_copies_files_and_registers() {
        let mut f = Fake::default();
        install(&mut f, &opts(source_with_files("a"), false)).expect("install");
        assert_eq!(
            f.log[0], "stop",
            "running copy is stopped before files are replaced"
        );
        for file in FILES {
            assert!(f.log.contains(&format!("copy {file}")));
        }
        assert!(f.log.contains(&"lnk+ WiMac.lnk".to_string()));
        assert!(
            f.log
                .iter()
                .any(|l| l.ends_with(r"Uninstall\WiMac\UninstallString"))
        );
        assert!(
            f.log.contains(&format!("del {RUN_KEY}\\{RUN_VALUE}")),
            "start at login off: any old Run value is removed, none added"
        );
        assert!(
            !f.log
                .iter()
                .any(|l| l.starts_with(&format!("set {RUN_KEY}")))
        );
    }

    #[test]
    fn start_at_login_only_when_chosen() {
        let mut f = Fake::default();
        install(&mut f, &opts(source_with_files("b"), true)).expect("install");
        assert!(f.log.contains(&format!("set {RUN_KEY}\\{RUN_VALUE}")));
        assert_eq!(
            run_command(Path::new("C:/P/WiMac")),
            "\"C:/P/WiMac\\wimac.exe\""
        );
    }

    #[test]
    fn install_refuses_an_incomplete_package_before_changing_anything() {
        let src = source_with_files("c");
        std::fs::remove_file(src.join("wimac-bar.exe")).expect("rm");
        let mut f = Fake::default();
        let err = install(&mut f, &opts(src, false)).unwrap_err();
        assert!(err.contains("wimac-bar.exe"));
        assert!(f.log.is_empty(), "nothing touched");
    }

    #[test]
    fn uninstall_removes_everything_and_data_only_when_asked() {
        let dir = Path::new("X:/Programs/WiMac");
        let mut f = Fake::default();
        uninstall(&mut f, dir, None).expect("uninstall");
        assert_eq!(
            f.log,
            [
                "stop".to_string(),
                format!("del {RUN_KEY}\\{RUN_VALUE}"),
                format!("delkey {DESKTOP_MENU_KEY}"),
                "lnk- WiMac.lnk".into(),
                format!("rmdir {}", dir.display()),
                format!("delkey {UNINSTALL_KEY}"),
            ]
        );
        let mut f = Fake::default();
        uninstall(&mut f, dir, Some(Path::new("X:/Data/WiMac"))).expect("uninstall");
        assert!(f.log.contains(&"rmdir X:/Data/WiMac".to_string()));
    }

    #[test]
    fn uninstall_continues_past_a_locked_folder() {
        let mut f = Fake {
            fail: Some("rmdir"),
            ..Fake::default()
        };
        let err = uninstall(&mut f, Path::new("X:/P"), None).unwrap_err();
        assert_eq!(err, "locked");
        assert!(
            f.log.contains(&format!("delkey {UNINSTALL_KEY}")),
            "entry still removed"
        );
    }

    #[test]
    fn uninstall_entry_points_at_the_installed_setup() {
        let v = uninstall_values(Path::new("C:/P/WiMac"), "1.2.3");
        let get = |n: &str| v.iter().find(|(k, _)| *k == n).map(|(_, v)| v.clone());
        assert_eq!(get("DisplayVersion"), Some(Value::Text("1.2.3".into())));
        assert_eq!(
            get("UninstallString"),
            Some(Value::Text(
                "\"C:/P/WiMac\\wimac-setup.exe\" --uninstall".into()
            ))
        );
        assert_eq!(get("NoModify"), Some(Value::Number(1)));
    }
}
