//! User-initiated diagnostics export: a folder with a plain-text report, the
//! configuration and the most recent logs, for attaching to a bug report.
//!
//! Nothing is collected or sent automatically. Logs never contain
//! notification text, window titles or other personal content by design;
//! `config.toml` can contain paths of pinned apps, and the report says so.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Number of most recent log files included.
pub const MAX_LOGS: usize = 3;

/// Facts gathered by the caller for the report.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// WiMac version.
    pub version: String,
    /// Windows version line, e.g. "Windows 11 24H2 (build 26200)".
    pub windows: String,
    /// One line per display.
    pub displays: Vec<String>,
    /// Local time the export was made, human readable.
    pub created: String,
}

/// Pure: the report text.
pub fn report_text(f: &Facts) -> String {
    let mut s = String::new();
    s.push_str("WiMac diagnostics\n=================\n\n");
    s.push_str(&format!(
        "Created:  {}\nWiMac:    {}\nWindows:  {}\n\n",
        f.created, f.version, f.windows
    ));
    s.push_str("Displays\n--------\n");
    if f.displays.is_empty() {
        s.push_str("(none reported)\n");
    }
    for d in &f.displays {
        s.push_str(&format!("- {d}\n"));
    }
    s.push_str(
        "\nContents\n--------\n\
         - report.txt   this file\n\
         - config.toml  WiMac settings (may include paths of pinned apps)\n\
         - logs/        the most recent WiMac log files\n\n\
         Logs do not contain notification text, window titles or other\n\
         personal content. Review the folder before sharing it.\n",
    );
    s
}

/// Pure: a folder name that is valid on Windows (no `:` and similar).
pub fn folder_name(stamp: &str) -> String {
    let clean: String = stamp
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '-' } else { c })
        .collect();
    format!("WiMac diagnostics {clean}")
}

/// The `n` most recently modified files in `dir` (missing dir: none).
fn newest_files(dir: &Path, n: usize) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    files.into_iter().take(n).map(|(_, p)| p).collect()
}

/// Write the diagnostics folder under `parent` and return its path. A
/// missing config or log folder is noted, not an error.
pub fn export(
    parent: &Path,
    stamp: &str,
    facts: &Facts,
    config_file: &Path,
    log_dir: &Path,
) -> io::Result<PathBuf> {
    let mut dir = parent.join(folder_name(stamp));
    let mut n = 2;
    while dir.exists() {
        dir = parent.join(format!("{} ({n})", folder_name(stamp)));
        n += 1;
    }
    fs::create_dir_all(dir.join("logs"))?;
    fs::write(dir.join("report.txt"), report_text(facts))?;
    if config_file.is_file() {
        fs::copy(config_file, dir.join("config.toml"))?;
    }
    for log in newest_files(log_dir, MAX_LOGS) {
        if let Some(name) = log.file_name() {
            fs::copy(&log, dir.join("logs").join(name))?;
        }
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wimac-diag-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("temp");
        d
    }

    #[test]
    fn report_lists_facts_and_privacy_note() {
        let t = report_text(&Facts {
            version: "0.0.1".into(),
            windows: "Windows 11 (build 26200)".into(),
            displays: vec!["2560x1600 @ 125% (primary)".into()],
            created: "2026-11-21 14:30".into(),
        });
        assert!(t.contains("WiMac:    0.0.1") && t.contains("build 26200"));
        assert!(t.contains("- 2560x1600 @ 125% (primary)"));
        assert!(t.contains("do not contain notification text"));
    }

    #[test]
    fn folder_names_are_valid_on_windows() {
        assert_eq!(
            folder_name("2026-11-21 14:30"),
            "WiMac diagnostics 2026-11-21 14-30"
        );
    }

    #[test]
    fn export_copies_config_and_newest_logs_only() {
        let root = temp("export");
        let (data, out) = (root.join("data"), root.join("out"));
        let logs = data.join("logs");
        fs::create_dir_all(&logs).expect("logs");
        fs::create_dir_all(&out).expect("out");
        fs::write(data.join("config.toml"), "version = 1\n").expect("config");
        for i in 0..5 {
            fs::write(logs.join(format!("wimac.{i}.log")), format!("log {i}")).expect("log");
            // Distinct modification times, oldest first.
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let dir = export(
            &out,
            "s",
            &Facts::default(),
            &data.join("config.toml"),
            &logs,
        )
        .expect("export");
        assert!(dir.join("report.txt").is_file() && dir.join("config.toml").is_file());
        let mut names: Vec<String> = fs::read_dir(dir.join("logs"))
            .expect("read")
            .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["wimac.2.log", "wimac.3.log", "wimac.4.log"]);
        // A second export the same minute gets its own folder.
        let again = export(
            &out,
            "s",
            &Facts::default(),
            &data.join("config.toml"),
            &logs,
        )
        .expect("again");
        assert_ne!(dir, again);
    }

    #[test]
    fn missing_config_and_logs_are_not_errors() {
        let root = temp("missing");
        let dir = export(
            &root,
            "x",
            &Facts::default(),
            &root.join("nope.toml"),
            &root.join("nologs"),
        )
        .expect("export");
        assert!(dir.join("report.txt").is_file());
    }
}
