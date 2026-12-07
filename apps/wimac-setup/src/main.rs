//! WiMac setup: per-user install and uninstall, no admin.
//!
//! ```text
//! wimac-setup                      install from this folder (setup window)
//! wimac-setup --silent [--start-at-login] [--dir <path>]
//! wimac-setup --uninstall [--silent] [--remove-data] [--dir <path>]
//! ```
//!
//! See `docs/INSTALL.md` for exactly what is written and removed.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod plan;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod wizard;

use std::path::PathBuf;

/// Parsed command line.
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    uninstall: bool,
    silent: bool,
    start_at_login: bool,
    remove_data: bool,
    /// Uninstall is running from a temporary copy (so it can delete itself).
    relocated: bool,
    dir: Option<PathBuf>,
}

fn parse(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args::default();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--uninstall" => a.uninstall = true,
            "--silent" => a.silent = true,
            "--start-at-login" => a.start_at_login = true,
            "--remove-data" => a.remove_data = true,
            "--relocated" => a.relocated = true,
            "--dir" => a.dir = Some(it.next().ok_or("--dir needs a path")?.into()),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(a)
}

#[cfg(not(windows))]
fn main() {
    eprintln!("wimac-setup runs on Windows only");
}

#[cfg(windows)]
fn main() {
    std::process::exit(app::run());
}

#[cfg(windows)]
mod app {
    use super::*;
    use crate::plan::{self, InstallOptions};
    use crate::wizard::{self, Choices, Mode};
    use std::path::Path;

    fn default_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("WiMac"))
    }

    fn data_dir() -> Option<PathBuf> {
        let p = wimac_core::paths::Paths::user_default().ok()?;
        p.config_file().parent().map(|d| d.to_path_buf())
    }

    /// Append a line to `%TEMP%\wimac-setup.log` (paths and decisions only;
    /// no personal data beyond the install folder).
    fn log(line: &str) {
        use std::io::Write;
        let path = std::env::temp_dir().join("wimac-setup.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{secs}] {line}");
        }
    }

    /// Already installed: the program is in `dir`, or Windows lists WiMac
    /// under Installed apps.
    fn installed(dir: &Path) -> bool {
        dir.join("wimac.exe").is_file() || crate::win::uninstall_entry_exists()
    }

    fn launch(dir: &Path) {
        let _ = std::process::Command::new(dir.join("wimac.exe")).spawn();
    }

    pub fn run() -> i32 {
        let args = match parse(std::env::args().skip(1)) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("wimac-setup: {e}");
                return 2;
            }
        };
        let Some(dir) = args.dir.clone().or_else(default_dir) else {
            eprintln!("wimac-setup: couldn't find the local app data folder");
            return 1;
        };
        if args.uninstall {
            uninstall(&args, &dir)
        } else {
            install(&args, &dir)
        }
    }

    fn install(args: &Args, dir: &Path) -> i32 {
        let Some(source) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
        else {
            return 1;
        };
        let target = dir.to_path_buf();
        let options = move |start_at_login: bool| InstallOptions {
            source: source.clone(),
            dir: target.clone(),
            start_at_login,
            version: wimac_core::version::version(),
        };
        if args.silent {
            return match plan::install(&mut crate::win::Win, &options(args.start_at_login)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("wimac-setup: {e}");
                    1
                }
            };
        }
        let upgrade = installed(dir);
        log(&format!(
            "setup {} from {}: install dir {} (wimac.exe present: {}), upgrade: {upgrade}",
            wimac_core::version::version(),
            std::env::current_exe()
                .map(|e| e.display().to_string())
                .unwrap_or_default(),
            dir.display(),
            dir.join("wimac.exe").is_file(),
        ));
        let make = options.clone();
        let work: wizard::Work = Box::new(move |c: Choices| {
            plan::install(&mut crate::win::Win, &make(c.start_at_login))
        });
        let mode = Mode::Install {
            dir: dir.to_path_buf(),
            upgrade,
        };
        let defaults = Choices {
            start_at_login: args.start_at_login,
            launch: true,
            remove_data: false,
        };
        let result = wizard::run(mode, defaults, work);
        log(&format!(
            "install finished: {}",
            if result.is_some() {
                "ok"
            } else {
                "cancelled or failed"
            }
        ));
        match result {
            Some(c) => {
                if c.launch {
                    launch(dir);
                }
                0
            }
            None => 1,
        }
    }

    fn uninstall(args: &Args, dir: &Path) -> i32 {
        // A running exe can't delete itself: when started from the install
        // folder, hand over to a temporary copy before showing anything.
        if !args.relocated
            && let Ok(exe) = std::env::current_exe()
            && exe.starts_with(dir)
        {
            let temp =
                std::env::temp_dir().join(format!("wimac-uninstall-{}.exe", std::process::id()));
            if std::fs::copy(&exe, &temp).is_ok() {
                let mut cmd = std::process::Command::new(&temp);
                cmd.args(["--uninstall", "--relocated", "--dir"]).arg(dir);
                if args.silent {
                    cmd.arg("--silent");
                }
                if args.remove_data {
                    cmd.arg("--remove-data");
                }
                if cmd.spawn().is_ok() {
                    return 0;
                }
            }
        }
        let owned = dir.to_path_buf();
        let remove = move |remove_data: bool| {
            let data = if remove_data { data_dir() } else { None };
            plan::uninstall(&mut crate::win::Win, &owned, data.as_deref())
        };
        if args.silent {
            return match remove(args.remove_data) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("wimac-setup: {e}");
                    1
                }
            };
        }
        let work: wizard::Work = Box::new(move |c: Choices| remove(c.remove_data));
        let defaults = Choices {
            remove_data: args.remove_data,
            ..Choices::default()
        };
        match wizard::run(
            Mode::Uninstall {
                dir: dir.to_path_buf(),
            },
            defaults,
            work,
        ) {
            Some(_) => 0,
            None => 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Args, String> {
        parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_install_and_uninstall_flags() {
        assert_eq!(p(&[]).expect("ok"), Args::default());
        let a = p(&["--silent", "--start-at-login", "--dir", "D:/W"]).expect("ok");
        assert!(a.silent && a.start_at_login && !a.uninstall);
        assert_eq!(a.dir, Some(PathBuf::from("D:/W")));
        let a = p(&["--uninstall", "--remove-data"]).expect("ok");
        assert!(a.uninstall && a.remove_data && !a.silent);
        assert!(p(&["--dir"]).is_err());
        assert!(p(&["--bogus"]).is_err());
    }
}
