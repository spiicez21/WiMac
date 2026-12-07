//! Launches and supervises the top bar (`wimac-bar.exe`) as a child process.
//!
//! - Graceful stop: signal the bar's per-user quit event, wait up to
//!   [`STOP_TIMEOUT`], then terminate as a last resort.
//! - Crash restart: unexpected (non-zero) exits are restarted with the
//!   backoff from [`wimac_core::supervisor`]; after too many failures the core
//!   stops trying and keeps running without a bar.
//! - Nothing here changes shell, registry or startup state.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use wimac_core::paths::Paths;
use wimac_core::supervisor::{Decision, RestartPolicy, is_clean_exit};
use wimac_platform::win::signal_named_event;
use windows::Win32::Foundation::HANDLE;

use crate::win::EventLoop;

/// How long a graceful stop may take before the bar is terminated.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(3);
/// `CREATE_NO_WINDOW`: no console window for the bar.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Supervisor state for the bar process.
pub struct BarHost {
    exe: PathBuf,
    data_dir: Option<PathBuf>,
    quit_event: String,
    /// Where the bar's diagnostics go (see `bar_log`).
    bar_log: Option<PathBuf>,
    child: Option<Child>,
    policy: RestartPolicy,
    retry_timer: usize,
    epoch: Instant,
}

impl BarHost {
    /// Prepare supervision if `wimac-bar.exe` sits next to this executable.
    pub fn new(paths: &Paths, data_dir: Option<PathBuf>) -> Option<Self> {
        let exe = std::env::current_exe()
            .ok()?
            .with_file_name("wimac-bar.exe");
        if !exe.exists() {
            tracing::warn!(path = %exe.display(), "bar executable not found; running without bar");
            return None;
        }
        Some(Self {
            exe,
            data_dir,
            quit_event: format!("{}.Bar.quit", paths.instance_name()),
            bar_log: Some(paths.log_dir().join("wimac-bar.log")),
            child: None,
            policy: RestartPolicy::default(),
            retry_timer: 0,
            epoch: Instant::now(),
        })
    }

    /// Launch the bar.
    /// The bar is a GUI program with no console: its diagnostics (shortcut
    /// conflicts, unavailable devices) go to `logs\wimac-bar.log`, kept
    /// under 1 MB by rolling the previous file to `wimac-bar.log.old`.
    fn bar_log(&self) -> Stdio {
        let Some(path) = &self.bar_log else {
            return Stdio::null();
        };
        if std::fs::metadata(path).is_ok_and(|m| m.len() > 1_000_000) {
            let _ = std::fs::rename(path, path.with_extension("log.old"));
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null())
    }

    pub fn start(&mut self) {
        let mut cmd = Command::new(&self.exe);
        if let Some(d) = &self.data_dir {
            cmd.arg("--data-dir").arg(d);
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(self.bar_log())
            .creation_flags(CREATE_NO_WINDOW);
        match cmd.spawn() {
            Ok(child) => {
                tracing::info!(pid = child.id(), "bar started");
                self.child = Some(child);
            }
            Err(e) => tracing::error!(%e, "bar failed to start"),
        }
    }

    /// Process handle to wait on, while a bar is running.
    pub fn handle(&self) -> Option<HANDLE> {
        self.child
            .as_ref()
            .map(|c| HANDLE(c.as_raw_handle() as *mut _))
    }

    /// The bar process exited: decide whether and when to restart it.
    pub fn on_exit(&mut self, event_loop: &EventLoop) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let code = child
            .wait()
            .ok()
            .and_then(|s| s.code())
            .map(|c| c as u32)
            .unwrap_or(u32::MAX);
        if is_clean_exit(code) {
            tracing::info!("bar exited cleanly; not restarting");
            return;
        }
        let now = self.epoch.elapsed().as_millis() as u64;
        match self.policy.on_unexpected_exit(now) {
            Decision::Restart { delay_ms } => {
                tracing::warn!(code, delay_ms, "bar crashed; restarting");
                self.retry_timer = event_loop.set_timer(delay_ms);
            }
            Decision::GiveUp => tracing::error!(
                code,
                failures = self.policy.recent_failures(),
                "bar keeps crashing; giving up until WiMac restarts"
            ),
        }
    }

    /// A thread timer fired. Returns true if it was our restart timer.
    pub fn on_timer(&mut self, id: usize, event_loop: &EventLoop) -> bool {
        if id == 0 || id != self.retry_timer {
            return false;
        }
        event_loop.kill_timer(id);
        self.retry_timer = 0;
        self.start();
        true
    }

    /// Stop the bar gracefully, terminating it only if it does not respond.
    pub fn stop(&mut self, event_loop: &EventLoop) {
        if self.retry_timer != 0 {
            event_loop.kill_timer(self.retry_timer);
            self.retry_timer = 0;
        }
        let Some(mut child) = self.child.take() else {
            return;
        };
        let _ = signal_named_event(&self.quit_event);
        let deadline = Instant::now() + STOP_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                tracing::info!("bar stopped");
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        tracing::warn!("bar did not stop in time; terminating");
        let _ = child.kill();
        let _ = child.wait();
    }
}
