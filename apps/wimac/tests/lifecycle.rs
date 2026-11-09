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
            "--exit-after-secs",
            "1",
        ])
        .output()
        .expect("spawn second");
    assert_eq!(second.status.code(), Some(3), "{second:?}");
    assert!(first.wait().expect("wait").success());
}
