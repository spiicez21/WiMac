//! End-to-end: the core starts, creates config and logs, and exits cleanly.
#![cfg(windows)]

use std::fs;
use std::process::Command;

fn data_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("wimac-it-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    d
}

fn logs(dir: &std::path::Path) -> String {
    fs::read_dir(dir.join("logs"))
        .expect("log dir")
        .map(|e| fs::read_to_string(e.expect("entry").path()).expect("read"))
        .collect()
}

#[test]
fn runs_and_exits_cleanly_with_time_limit() {
    let dir = data_dir("clean");
    let out = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .args([
            "--data-dir",
            dir.to_str().expect("utf8"),
            "--no-ui",
            "--exit-after-secs",
            "1",
        ])
        .output()
        .expect("spawn");
    assert!(out.status.success(), "{out:?}");
    assert!(dir.join("config.toml").exists());
    let log = logs(&dir);
    assert!(log.contains("config created with defaults"), "{log}");
    assert!(log.contains("Running"), "{log}");
    assert!(log.contains("Stopped(TimeLimit)"), "{log}");
}

#[test]
fn recovers_from_corrupt_config() {
    let dir = data_dir("corrupt");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join("config.toml"), "version = [broken").expect("write");
    let out = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .args([
            "--data-dir",
            dir.to_str().expect("utf8"),
            "--no-ui",
            "--exit-after-secs",
            "1",
        ])
        .output()
        .expect("spawn");
    assert!(out.status.success(), "{out:?}");
    let backups = fs::read_dir(&dir)
        .expect("dir")
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().contains(".invalid-"))
        })
        .count();
    assert_eq!(backups, 1);
    assert!(logs(&dir).contains("defaults restored"));
}

#[test]
fn bad_arguments_exit_with_usage_code() {
    let out = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .arg("--nope")
        .output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn second_instance_exits_with_code_3() {
    let dir = data_dir("single");
    let mut first = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .args([
            "--data-dir",
            dir.to_str().expect("utf8"),
            "--no-ui",
            "--exit-after-secs",
            "4",
        ])
        .spawn()
        .expect("spawn first");
    // Wait until the first instance has initialised (its log exists).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !dir.join("logs").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let second = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .args([
            "--data-dir",
            dir.to_str().expect("utf8"),
            "--no-ui",
            "--exit-after-secs",
            "1",
        ])
        .output()
        .expect("spawn second");
    assert_eq!(second.status.code(), Some(3), "{second:?}");
    assert!(first.wait().expect("wait").success());
}

fn wimac(dir: &std::path::Path, extra: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wimac"))
        .arg("--data-dir")
        .arg(dir)
        .args(extra)
        .output()
        .expect("spawn")
}

fn wait_for_log(dir: &std::path::Path, needle: &str, count: usize) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if dir.join("logs").exists() && logs(dir).matches(needle).count() >= count {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

#[test]
fn quit_and_restart_commands_control_the_running_core() {
    let dir = data_dir("control");
    assert_eq!(
        wimac(&dir, &["--quit"]).status.code(),
        Some(4),
        "not running yet"
    );

    let mut first = Command::new(env!("CARGO_BIN_EXE_wimac"))
        .arg("--data-dir")
        .arg(&dir)
        .args(["--no-ui", "--exit-after-secs", "20"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn first");
    assert!(wait_for_log(&dir, "state=Running", 1));

    // Restart: the first core stops with reason Restart and a new one starts.
    assert!(wimac(&dir, &["--restart"]).status.success());
    assert!(first.wait().expect("wait").success());
    assert!(logs(&dir).contains("Stopped(Restart)"));
    assert!(
        wait_for_log(&dir, "state=Running", 2),
        "restarted core runs"
    );

    // Quit: the restarted core stops cleanly and leaves no running marker.
    assert!(wimac(&dir, &["--quit"]).status.success());
    assert!(wait_for_log(&dir, "Stopped(UserRequest)", 1));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while dir.join("core.running").exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!dir.join("core.running").exists());
}

#[test]
fn repeated_unclean_exits_force_safe_mode() {
    let dir = data_dir("crashloop");
    fs::create_dir_all(&dir).expect("mkdir");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    // Two recent crashes on record, and the last run left its marker behind.
    fs::write(
        dir.join("crash-history"),
        format!("{}\n{}\n", now - 20, now - 10),
    )
    .expect("w");
    fs::write(dir.join("core.running"), "x").expect("w");
    let out = wimac(&dir, &["--no-ui", "--exit-after-secs", "1"]);
    assert!(out.status.success(), "{out:?}");
    let log = logs(&dir);
    assert!(
        log.contains("previous run did not shut down cleanly"),
        "{log}"
    );
    assert!(log.contains("crash-loop guard"), "{log}");
    assert!(
        !dir.join("core.running").exists(),
        "clean exit clears marker"
    );
}
