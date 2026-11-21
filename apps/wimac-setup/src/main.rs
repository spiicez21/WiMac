//! WiMac setup: per-user install and uninstall, no admin.
//!
//! ```text
//! wimac-setup                      install from this folder (asks first)
//! wimac-setup --silent [--start-at-login] [--dir <path>]
//! wimac-setup --uninstall [--silent] [--remove-data] [--dir <path>]
//! ```
//!
//! See `docs/INSTALL.md` for exactly what is written and removed.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod plan;
#[cfg(windows)]
mod win;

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
    use windows::Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_YESNO,
        MESSAGEBOX_STYLE, MessageBoxW,
    };
    use windows_core::HSTRING;

    fn ask(text: &str, style: MESSAGEBOX_STYLE) -> bool {
        // SAFETY: plain modal message box with owned strings.
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(text),
                &HSTRING::from("WiMac Setup"),
                style,
            ) == IDYES
        }
    }

    fn tell(text: &str, error: bool) {
        let icon = if error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
        // SAFETY: as above.
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(text),
                &HSTRING::from("WiMac Setup"),
                icon,
            )
        };
    }

    fn default_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("WiMac"))
    }

    fn data_dir() -> Option<PathBuf> {
        let p = wimac_core::paths::Paths::user_default().ok()?;
        p.config_file().parent().map(|d| d.to_path_buf())
    }

    pub fn run() -> i32 {
        let args = match parse(std::env::args().skip(1)) {
            Ok(a) => a,
            Err(e) => {
                tell(&e, true);
                return 2;
            }
        };
        let Some(dir) = args.dir.clone().or_else(default_dir) else {
            tell("Couldn't find your local app data folder.", true);
            return 1;
        };
        let result = if args.uninstall {
            uninstall(&args, &dir)
        } else {
            install(&args, &dir)
        };
        match result {
            Ok(Some(done)) => {
                if !args.silent {
                    tell(&done, false);
                }
                0
            }
            Ok(None) => 0, // cancelled, or handed over to a relocated copy
            Err(e) => {
                if !args.silent {
                    tell(&e, true);
                }
                eprintln!("wimac-setup: {e}");
                1
            }
        }
    }

    fn install(args: &Args, dir: &std::path::Path) -> Result<Option<String>, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let source = exe.parent().ok_or("No setup folder.")?.to_path_buf();
        let version = env!("CARGO_PKG_VERSION");
        let mut start_at_login = args.start_at_login;
        if !args.silent {
            if !ask(
                &format!(
                    "Install WiMac {version} for your account?\n\n\
                     Folder: {}\n\nNo administrator rights are needed. Explorer and \
                     the Windows taskbar stay as they are.",
                    dir.display()
                ),
                MB_YESNO | MB_ICONQUESTION,
            ) {
                return Ok(None);
            }
            start_at_login = ask(
                "Start WiMac when you sign in?\n\nYou can change this later in Windows \
                 Settings > Apps > Startup.",
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
            );
        }
        plan::install(
            &mut crate::win::Win,
            &InstallOptions {
                source,
                dir: dir.to_path_buf(),
                start_at_login,
                version: version.into(),
            },
        )?;
        if !args.silent
            && ask(
                "WiMac is installed. Start it now?",
                MB_YESNO | MB_ICONQUESTION,
            )
        {
            let _ = std::process::Command::new(dir.join("wimac.exe")).spawn();
        }
        Ok(Some(
            "WiMac is installed. Find it in the Start menu.".into(),
        ))
    }

    fn uninstall(args: &Args, dir: &std::path::Path) -> Result<Option<String>, String> {
        let mut remove_data = args.remove_data;
        if !args.relocated {
            if !args.silent {
                if !ask("Uninstall WiMac?", MB_YESNO | MB_ICONQUESTION) {
                    return Ok(None);
                }
                remove_data = ask(
                    "Also remove your WiMac settings and logs?",
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                );
            }
            // A running exe can't delete itself: when run from the install
            // folder, continue from a temporary copy.
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            if exe.starts_with(dir) {
                let temp = std::env::temp_dir()
                    .join(format!("wimac-uninstall-{}.exe", std::process::id()));
                std::fs::copy(&exe, &temp)
                    .map_err(|e| format!("Couldn't prepare uninstall: {e}"))?;
                let mut cmd = std::process::Command::new(&temp);
                cmd.args(["--uninstall", "--relocated", "--dir"]).arg(dir);
                if args.silent {
                    cmd.arg("--silent");
                }
                if remove_data {
                    cmd.arg("--remove-data");
                }
                cmd.spawn()
                    .map_err(|e| format!("Couldn't start uninstall: {e}"))?;
                return Ok(None);
            }
        }
        let data = if remove_data { data_dir() } else { None };
        plan::uninstall(&mut crate::win::Win, dir, data.as_deref())?;
        Ok(Some(if remove_data {
            "WiMac and its settings were removed.".into()
        } else {
            "WiMac was removed. Your settings were kept.".into()
        }))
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
