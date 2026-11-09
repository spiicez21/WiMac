//! Structured logging to daily-rotated files.
//!
//! Lines carry an RFC 3339 timestamp, level, module target and message. Do not
//! log secrets, file contents, window titles or other personal data.

use std::io;
use std::path::Path;

use tracing::level_filters::LevelFilter;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use wimac_config::LogLevel;

/// Environment variable that overrides the configured level (e.g. `debug`).
pub const LEVEL_ENV: &str = "WIMAC_LOG";
/// Number of daily log files kept.
pub const MAX_LOG_FILES: usize = 7;

/// Keeps the background log writer alive; dropping it flushes pending lines.
#[must_use = "dropping the guard stops log output"]
pub struct LogGuard {
    _worker: WorkerGuard,
}

/// Map the config level, letting a valid [`LEVEL_ENV`] value override it.
pub fn effective_level(configured: LogLevel, env: Option<&str>) -> LevelFilter {
    let from_env = env.and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
        "off" => Some(LevelFilter::OFF),
        "error" => Some(LevelFilter::ERROR),
        "warn" => Some(LevelFilter::WARN),
        "info" => Some(LevelFilter::INFO),
        "debug" => Some(LevelFilter::DEBUG),
        "trace" => Some(LevelFilter::TRACE),
        _ => None,
    });
    from_env.unwrap_or(match configured {
        LogLevel::Error => LevelFilter::ERROR,
        LogLevel::Warn => LevelFilter::WARN,
        LogLevel::Info => LevelFilter::INFO,
        LogLevel::Debug => LevelFilter::DEBUG,
        LogLevel::Trace => LevelFilter::TRACE,
    })
}

/// Build a file subscriber without installing it.
pub fn build(
    dir: &Path,
    level: LevelFilter,
) -> io::Result<(impl tracing::Subscriber + Send + Sync + 'static, LogGuard)> {
    std::fs::create_dir_all(dir)?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("wimac")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(dir)
        .map_err(io::Error::other)?;
    let (writer, worker) = tracing_appender::non_blocking(appender);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true)
        .with_max_level(level)
        .finish();
    Ok((subscriber, LogGuard { _worker: worker }))
}

/// Install the process-wide logger. Call once at startup.
pub fn init(dir: &Path, configured: LogLevel) -> io::Result<LogGuard> {
    let env = std::env::var(LEVEL_ENV).ok();
    let (subscriber, guard) = build(dir, effective_level(configured, env.as_deref()))?;
    tracing::subscriber::set_global_default(subscriber).map_err(io::Error::other)?;
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_config_and_ignores_junk() {
        assert_eq!(effective_level(LogLevel::Info, None), LevelFilter::INFO);
        assert_eq!(
            effective_level(LogLevel::Info, Some(" DEBUG ")),
            LevelFilter::DEBUG
        );
        assert_eq!(
            effective_level(LogLevel::Warn, Some("loud")),
            LevelFilter::WARN
        );
        assert_eq!(
            effective_level(LogLevel::Trace, Some("off")),
            LevelFilter::OFF
        );
    }

    #[test]
    fn writes_structured_lines_and_filters_by_level() {
        let dir = std::env::temp_dir().join(format!("wimac-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (subscriber, guard) = build(&dir, LevelFilter::INFO).expect("build");
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(target: "wimac::test", answer = 42, "core started");
            tracing::debug!(target: "wimac::test", "hidden");
        });
        drop(guard); // flush

        let mut text = String::new();
        for entry in std::fs::read_dir(&dir).expect("dir") {
            let path = entry.expect("entry").path();
            assert!(
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("wimac.")
            );
            text += &std::fs::read_to_string(path).expect("read");
        }
        assert!(text.contains("INFO"), "{text}");
        assert!(text.contains("wimac::test"), "{text}");
        assert!(text.contains("core started answer=42"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
    }
}
