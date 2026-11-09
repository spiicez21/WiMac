//! WiMac core process.
//!
//! M1: headless. Loads (and if needed recovers) config, starts logging, runs an
//! event-driven message loop and shuts down cleanly on Ctrl+C, console close,
//! or Windows sign-out/shutdown. It changes no shell, registry or startup state.
//!
//! Flags: `--data-dir <path>` (default `%LOCALAPPDATA%\WiMac`),
//! `--exit-after-secs <n>` (tests and diagnostics).

use std::path::PathBuf;
use std::process::ExitCode;

use wimac_config::LoadStatus;
use wimac_core::lifecycle::{Event, Lifecycle, ShutdownReason, State};
use wimac_core::logging;
use wimac_core::paths::Paths;

#[cfg(windows)]
mod win;

/// Exit code when another core already runs for the same data directory.
const EXIT_ALREADY_RUNNING: u8 = 3;

/// Command-line options.
#[derive(Debug, Default)]
struct Args {
    data_dir: Option<PathBuf>,
    exit_after_secs: Option<u32>,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data-dir" => {
                args.data_dir = Some(it.next().ok_or("--data-dir needs a path")?.into())
            }
            "--exit-after-secs" => {
                let v = it.next().ok_or("--exit-after-secs needs a number")?;
                args.exit_after_secs = Some(v.parse().map_err(|_| format!("bad number: {v}"))?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("wimac: {e}");
            return ExitCode::from(2);
        }
    };
    let paths = match args
        .data_dir
        .clone()
        .map(Paths::at)
        .map(Ok)
        .unwrap_or_else(Paths::user_default)
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("wimac: cannot resolve data directory: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Before touching config or logs, make sure we are the only core for this data dir.
    #[cfg(windows)]
    let _instance = match wimac_platform::win::acquire_instance(&paths.instance_name()) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            eprintln!("wimac: already running for {}", paths.root.display());
            return ExitCode::from(EXIT_ALREADY_RUNNING);
        }
        Err(e) => {
            eprintln!("wimac: single-instance check failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Config first (its level drives logging); report recovery once logging is up.
    let (config, status) = match wimac_config::load_or_recover(&paths.config_file()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("wimac: cannot load config: {e}");
            return ExitCode::FAILURE;
        }
    };
    let _log = match logging::init(&paths.log_dir(), config.log.level) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("wimac: cannot start logging: {e}");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "core starting");
    match &status {
        LoadStatus::Loaded => tracing::info!("config loaded"),
        LoadStatus::CreatedDefault => tracing::info!("config created with defaults"),
        LoadStatus::Recovered { backup, reason } => {
            tracing::warn!(backup = %backup.display(), %reason, "config was invalid; defaults restored");
        }
    }
    if config.general.safe_mode {
        tracing::warn!("safe mode enabled");
    }

    let mut lifecycle = Lifecycle::new();
    let reason = run(&mut lifecycle, &args);
    let code = if reason == ShutdownReason::StartupFailed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    };
    tracing::info!(?reason, "core stopped");
    code
}

fn transition(lifecycle: &mut Lifecycle, event: Event) {
    match lifecycle.apply(event) {
        Ok(state) => tracing::info!(?state, "lifecycle"),
        Err(e) => tracing::error!(%e, "lifecycle"),
    }
}

#[cfg(windows)]
fn run(lifecycle: &mut Lifecycle, args: &Args) -> ShutdownReason {
    let reason = match win::EventLoop::new(args.exit_after_secs) {
        Ok(event_loop) => {
            transition(lifecycle, Event::Started);
            let reason = event_loop.run();
            transition(lifecycle, Event::Stop(reason));
            reason
        }
        Err(e) => {
            tracing::error!(%e, "event loop failed to start");
            transition(lifecycle, Event::Stop(ShutdownReason::StartupFailed));
            ShutdownReason::StartupFailed
        }
    };
    // Future: stop modules here, then report completion.
    transition(lifecycle, Event::Stopped);
    win::shutdown_complete();
    debug_assert!(matches!(lifecycle.state(), State::Stopped(_)));
    reason
}

#[cfg(not(windows))]
fn run(lifecycle: &mut Lifecycle, _args: &Args) -> ShutdownReason {
    tracing::error!("WiMac core only runs on Windows");
    transition(lifecycle, Event::Stop(ShutdownReason::StartupFailed));
    transition(lifecycle, Event::Stopped);
    ShutdownReason::StartupFailed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Result<Args, String> {
        parse_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_flags() {
        let a = args(&["--data-dir", "D:/x", "--exit-after-secs", "3"]).expect("ok");
        assert_eq!(a.data_dir, Some(PathBuf::from("D:/x")));
        assert_eq!(a.exit_after_secs, Some(3));
        assert!(args(&[]).expect("ok").data_dir.is_none());
    }

    #[test]
    fn rejects_bad_flags() {
        assert!(args(&["--bogus"]).is_err());
        assert!(args(&["--data-dir"]).is_err());
        assert!(args(&["--exit-after-secs", "soon"]).is_err());
    }
}
