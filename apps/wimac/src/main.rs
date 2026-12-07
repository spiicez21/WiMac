//! WiMac core process.
//!
//! M1: headless. Loads (and if needed recovers) config, starts logging, runs an
//! event-driven loop and shuts down cleanly on Ctrl+C, console close, Windows
//! sign-out/shutdown, or `wimac --quit`. It changes no shell, registry or
//! startup state.
//!
//! Flags:
//! - `--data-dir <path>`: data directory (default `%LOCALAPPDATA%\WiMac`).
//! - `--safe-mode`: disable optional modules and effects for this run.
//! - `--quit` / `--restart`: ask the running core to quit or restart.
//! - `--today`: open the bar's Today panel (WiMac starts if it isn't running).
//!   `--restart` with no running core simply starts one.
//! - `--exit-after-secs <n>`: stop after n seconds (tests, diagnostics).
//! - `--no-ui`: run headless, without the bar.
//!
//! Exit codes: 0 ok, 1 failure, 2 bad arguments, 3 already running, 4 not running.
//!
//! A GUI-subsystem program, so starting WiMac from the Start menu or setup
//! opens no console window (closing one used to quit WiMac). When run from a
//! terminal it attaches to that terminal, so messages and Ctrl+C still work.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use wimac_config::LoadStatus;
use wimac_core::crashguard::CrashGuard;
use wimac_core::lifecycle::{Event, Lifecycle, ShutdownReason, State};
use wimac_core::logging;
use wimac_core::paths::Paths;

#[cfg(windows)]
mod bar_host;
#[cfg(windows)]
mod win;

/// Another core already runs for the same data directory.
const EXIT_ALREADY_RUNNING: u8 = 3;
/// `--quit` was given but no core is running.
const EXIT_NOT_RUNNING: u8 = 4;

/// A request for an already-running core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Quit,
    Restart,
    /// Open the bar's Today panel (used by the desktop right-click menu).
    Today,
}

/// Command-line options.
#[derive(Debug, Default)]
struct Args {
    data_dir: Option<PathBuf>,
    exit_after_secs: Option<u32>,
    safe_mode: bool,
    /// Do not start UI modules (headless tests and diagnostics).
    no_ui: bool,
    command: Option<Command>,
}

impl Args {
    /// Arguments to pass to a restarted core (no one-shot flags).
    fn restart_args(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Some(d) = &self.data_dir {
            v.push("--data-dir".into());
            v.push(d.to_string_lossy().into_owned());
        }
        if self.safe_mode {
            v.push("--safe-mode".into());
        }
        v
    }
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    let set_command = |args: &mut Args, c: Command| {
        if args.command.replace(c).is_some() {
            Err("--quit and --restart are mutually exclusive".to_string())
        } else {
            Ok(())
        }
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            "--data-dir" => {
                args.data_dir = Some(it.next().ok_or("--data-dir needs a path")?.into())
            }
            "--exit-after-secs" => {
                let v = it.next().ok_or("--exit-after-secs needs a number")?;
                args.exit_after_secs = Some(v.parse().map_err(|_| format!("bad number: {v}"))?);
            }
            "--safe-mode" => args.safe_mode = true,
            "--no-ui" => args.no_ui = true,
            "--quit" => set_command(&mut args, Command::Quit)?,
            "--restart" => set_command(&mut args, Command::Restart)?,
            "--today" => set_command(&mut args, Command::Today)?,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() -> ExitCode {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: no preconditions; fails harmlessly when there is no parent console.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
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
    platform_main(args, paths)
}

#[cfg(windows)]
fn platform_main(args: Args, paths: Paths) -> ExitCode {
    use wimac_platform::win::{NamedEvent, acquire_instance, signal_named_event};

    let base = paths.instance_name();
    let quit_name = format!("{base}.quit");
    let restart_name = format!("{base}.restart");
    let today_name = format!("{base}.Bar.today");

    // Before touching config or logs, make sure we are the only core for this data dir.
    let instance = match acquire_instance(&base) {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            let target = match args.command {
                Some(Command::Quit) => &quit_name,
                Some(Command::Restart) => &restart_name,
                Some(Command::Today) => &today_name,
                None => {
                    eprintln!("wimac: already running for {}", paths.root.display());
                    return ExitCode::from(EXIT_ALREADY_RUNNING);
                }
            };
            return match signal_named_event(target) {
                Ok(true) => ExitCode::SUCCESS,
                Ok(false) => {
                    eprintln!("wimac: running core is not accepting commands yet; try again");
                    ExitCode::FAILURE
                }
                Err(e) => {
                    eprintln!("wimac: cannot signal running core: {e}");
                    ExitCode::FAILURE
                }
            };
        }
        Err(e) => {
            eprintln!("wimac: single-instance check failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    if args.command == Some(Command::Quit) {
        eprintln!("wimac: not running");
        return ExitCode::from(EXIT_NOT_RUNNING);
    }
    let controls = match (
        NamedEvent::create(&quit_name),
        NamedEvent::create(&restart_name),
    ) {
        (Ok(q), Ok(r)) => (q, r),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("wimac: cannot create control events: {e}");
            return ExitCode::FAILURE;
        }
    };

    let Some((log_guard, crash_guard, safe_mode)) = start_services(&args, &paths) else {
        return ExitCode::FAILURE;
    };

    let mut lifecycle = Lifecycle::new();
    let reason = match win::EventLoop::new(args.exit_after_secs, controls.0.raw(), controls.1.raw())
    {
        Ok(event_loop) => {
            transition(&mut lifecycle, Event::Started);
            // Optional UI modules: none in safe mode.
            let mut bar = if args.no_ui {
                None
            } else if safe_mode {
                tracing::warn!("safe mode: bar not started");
                None
            } else {
                bar_host::BarHost::new(&paths, args.data_dir.clone())
            };
            // A taskbar hidden by an earlier run that ended abnormally comes
            // back before anything else starts (ADR-015).
            let taskbar_state = paths
                .config_file()
                .parent()
                .map(wimac_platform::win::taskbar::state_file);
            let restore_taskbar = || {
                if let Some(s) = &taskbar_state {
                    wimac_platform::win::taskbar::restore(s);
                }
            };
            restore_taskbar();
            if let Some(b) = bar.as_mut() {
                b.start();
            }
            let reason = loop {
                match event_loop.wait(bar.as_ref().and_then(|b| b.handle())) {
                    win::LoopEvent::Stop(r) => break r,
                    win::LoopEvent::ChildExited => {
                        // The bar is gone (quit or crash): never leave the
                        // desktop without a taskbar. A restarted bar hides it again.
                        restore_taskbar();
                        if let Some(b) = bar.as_mut() {
                            b.on_exit(&event_loop);
                        }
                    }
                    win::LoopEvent::Timer(id) => {
                        if let Some(b) = bar.as_mut() {
                            b.on_timer(id, &event_loop);
                        }
                    }
                }
            };
            transition(&mut lifecycle, Event::Stop(reason));
            if let Some(b) = bar.as_mut() {
                b.stop(&event_loop);
            }
            restore_taskbar();
            reason
        }
        Err(e) => {
            tracing::error!(%e, "event loop failed to start");
            transition(&mut lifecycle, Event::Stop(ShutdownReason::StartupFailed));
            ShutdownReason::StartupFailed
        }
    };
    // Future: stop modules here, then report completion.
    transition(&mut lifecycle, Event::Stopped);
    debug_assert!(matches!(lifecycle.state(), State::Stopped(_)));
    if let Err(e) = crash_guard.on_clean_exit() {
        tracing::warn!(%e, "could not clear running marker");
    }
    tracing::info!(?reason, "core stopped");
    win::shutdown_complete();

    if reason == ShutdownReason::Restart {
        // Release everything a new core needs before launching it.
        drop(controls);
        drop(instance);
        drop(log_guard);
        if let Err(e) = spawn_restart(&args) {
            eprintln!("wimac: restart failed: {e}");
            return ExitCode::FAILURE;
        }
    }
    if reason == ShutdownReason::StartupFailed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(windows)]
fn spawn_restart(args: &Args) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    /// `DETACHED_PROCESS`: the new core must not die with this console.
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    std::process::Command::new(std::env::current_exe()?)
        .args(args.restart_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS)
        .spawn()
        .map(drop)
}

#[cfg(not(windows))]
fn platform_main(_args: Args, _paths: Paths) -> ExitCode {
    eprintln!("wimac: the core only runs on Windows");
    ExitCode::FAILURE
}

/// Load config, start logging, run the crash-loop check. `None` = fatal error
/// (already reported on stderr).
#[cfg_attr(not(windows), allow(dead_code))]
fn start_services(args: &Args, paths: &Paths) -> Option<(logging::LogGuard, CrashGuard, bool)> {
    // Config first (its level drives logging); report recovery once logging is up.
    let (config, status) = match wimac_config::load_or_recover(&paths.config_file()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("wimac: cannot load config: {e}");
            return None;
        }
    };
    let log = match logging::init(&paths.log_dir(), config.log.level) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("wimac: cannot start logging: {e}");
            return None;
        }
    };
    tracing::info!(version = %wimac_core::version::display(), "core starting");
    match &status {
        LoadStatus::Loaded => tracing::info!("config loaded"),
        LoadStatus::CreatedDefault => tracing::info!("config created with defaults"),
        LoadStatus::Recovered { backup, reason } => {
            tracing::warn!(backup = %backup.display(), %reason, "config was invalid; defaults restored");
        }
    }

    let crash_guard = CrashGuard::new(&paths.root);
    let check = match crash_guard.on_start(unix_now()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(%e, "crash guard unavailable");
            eprintln!("wimac: cannot write run marker: {e}");
            return None;
        }
    };
    if check.last_run_unclean {
        tracing::warn!(
            recent_crashes = check.recent_crashes,
            "previous run did not shut down cleanly"
        );
    }
    let safe_mode = args.safe_mode || config.general.safe_mode || check.force_safe_mode;
    if safe_mode {
        let source = if args.safe_mode {
            "command line"
        } else if config.general.safe_mode {
            "config"
        } else {
            "crash-loop guard"
        };
        tracing::warn!(
            source,
            "safe mode enabled: optional modules and effects disabled"
        );
    }
    Some((log, crash_guard, safe_mode))
}

fn transition(lifecycle: &mut Lifecycle, event: Event) {
    match lifecycle.apply(event) {
        Ok(state) => tracing::info!(?state, "lifecycle"),
        Err(e) => tracing::error!(%e, "lifecycle"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Result<Args, String> {
        parse_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_flags() {
        let a = args(&[
            "--data-dir",
            "D:/x",
            "--exit-after-secs",
            "3",
            "--safe-mode",
        ])
        .expect("ok");
        assert_eq!(a.data_dir, Some(PathBuf::from("D:/x")));
        assert_eq!(a.exit_after_secs, Some(3));
        assert!(a.safe_mode);
        assert_eq!(args(&["--quit"]).expect("ok").command, Some(Command::Quit));
        assert_eq!(
            args(&["--today"]).expect("ok").command,
            Some(Command::Today)
        );
        assert!(
            args(&["--today", "--quit"]).is_err(),
            "one command at a time"
        );
        assert!(args(&[]).expect("ok").data_dir.is_none());
    }

    #[test]
    fn rejects_bad_flags() {
        assert!(args(&["--bogus"]).is_err());
        assert!(args(&["--data-dir"]).is_err());
        assert!(args(&["--exit-after-secs", "soon"]).is_err());
        assert!(args(&["--quit", "--restart"]).is_err());
    }

    #[test]
    fn restart_keeps_only_persistent_flags() {
        let a = args(&[
            "--data-dir",
            "D:/x",
            "--safe-mode",
            "--restart",
            "--exit-after-secs",
            "5",
        ])
        .expect("ok");
        assert_eq!(a.restart_args(), ["--data-dir", "D:/x", "--safe-mode"]);
    }
}
