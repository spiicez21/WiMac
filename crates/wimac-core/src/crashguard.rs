//! Crash-loop detection.
//!
//! The core writes a `core.running` marker at startup and removes it on clean
//! shutdown. If the marker is present at the next start, the previous run ended
//! uncleanly. [`CRASH_LIMIT`] unclean exits within [`WINDOW_SECS`] switch the
//! next start to safe mode, so a faulty module cannot trap the user.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Unclean exits within the window that trigger safe mode.
pub const CRASH_LIMIT: usize = 3;
/// Sliding window, in seconds.
pub const WINDOW_SECS: u64 = 600;

/// Pure decision: prune old entries, record an unclean exit if any, and decide.
///
/// Returns the updated history (unix seconds) and whether to force safe mode.
pub fn evaluate(history: &[u64], last_run_unclean: bool, now: u64) -> (Vec<u64>, bool) {
    let mut kept: Vec<u64> = history
        .iter()
        .copied()
        .filter(|&t| t <= now && now - t < WINDOW_SECS)
        .collect();
    if last_run_unclean {
        kept.push(now);
    }
    let safe = kept.len() >= CRASH_LIMIT;
    (kept, safe)
}

/// Marker and history files for one data directory.
#[derive(Debug, Clone)]
pub struct CrashGuard {
    marker: PathBuf,
    history: PathBuf,
}

/// Result of [`CrashGuard::on_start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartCheck {
    /// The previous run did not shut down cleanly.
    pub last_run_unclean: bool,
    /// Unclean exits currently inside the window.
    pub recent_crashes: usize,
    /// Safe mode should be forced for this run.
    pub force_safe_mode: bool,
}

impl CrashGuard {
    /// Guard files under `root`.
    pub fn new(root: &Path) -> Self {
        Self {
            marker: root.join("core.running"),
            history: root.join("crash-history"),
        }
    }

    /// Check the previous run, update history, and create the running marker.
    /// Call only while holding the single-instance guard.
    pub fn on_start(&self, now: u64) -> io::Result<StartCheck> {
        let unclean = self.marker.exists();
        let history: Vec<u64> = fs::read_to_string(&self.history)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect();
        let (kept, force) = evaluate(&history, unclean, now);
        if let Some(dir) = self.marker.parent() {
            fs::create_dir_all(dir)?;
        }
        let text: String = kept.iter().map(|t| format!("{t}\n")).collect();
        fs::write(&self.history, text)?;
        fs::write(&self.marker, now.to_string())?;
        Ok(StartCheck {
            last_run_unclean: unclean,
            recent_crashes: kept.len(),
            force_safe_mode: force,
        })
    }

    /// Record a clean shutdown by removing the marker.
    pub fn on_clean_exit(&self) -> io::Result<()> {
        match fs::remove_file(&self.marker) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn third_crash_in_window_forces_safe_mode() {
        let (h, safe) = evaluate(&[], true, 1000);
        assert!(!safe);
        let (h, safe) = evaluate(&h, true, 1100);
        assert!(!safe);
        let (h, safe) = evaluate(&h, true, 1200);
        assert!(safe);
        assert_eq!(h, [1000, 1100, 1200]);
    }

    #[test]
    fn old_crashes_age_out_and_clean_runs_add_nothing() {
        let (h, safe) = evaluate(&[100, 200], true, 100 + WINDOW_SECS + 1);
        assert_eq!(h, [200, 100 + WINDOW_SECS + 1]);
        assert!(!safe);
        let (h2, safe) = evaluate(&h, false, 100 + WINDOW_SECS + 2);
        assert_eq!(h2, h);
        assert!(!safe);
    }

    #[test]
    fn future_timestamps_from_clock_changes_are_dropped() {
        let (h, _) = evaluate(&[5000], false, 1000);
        assert!(h.is_empty());
    }

    #[test]
    fn marker_tracks_clean_and_unclean_exits() {
        let dir = std::env::temp_dir().join(format!("wimac-crash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let g = CrashGuard::new(&dir);
        let c = g.on_start(1000).expect("start");
        assert!(!c.last_run_unclean);
        g.on_clean_exit().expect("clean");
        assert!(!g.on_start(1001).expect("start").last_run_unclean);
        // No clean exit: simulated crashes.
        assert!(g.on_start(1002).expect("start").last_run_unclean);
        assert!(!g.on_start(1003).expect("start").force_safe_mode);
        let c = g.on_start(1004).expect("start");
        assert_eq!(c.recent_crashes, 3);
        assert!(c.force_safe_mode);
        g.on_clean_exit().expect("clean");
        g.on_clean_exit().expect("idempotent");
    }
}
