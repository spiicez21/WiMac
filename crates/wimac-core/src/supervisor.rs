//! Restart policy for supervised UI modules (the bar first).
//!
//! A module that exits unexpectedly is restarted with exponential backoff
//! (1 s, 2 s, 4 s … capped at [`MAX_DELAY_MS`]). If it fails [`MAX_FAILURES`]
//! times within [`WINDOW_MS`], supervision gives up so a broken module cannot
//! spin forever; the core keeps running and the desktop is unaffected.

/// Failures counted within this sliding window.
pub const WINDOW_MS: u64 = 120_000;
/// Failures within the window before giving up.
pub const MAX_FAILURES: usize = 5;
/// Longest restart delay.
pub const MAX_DELAY_MS: u32 = 30_000;

/// What to do after an unexpected exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Restart after this many milliseconds.
    Restart {
        /// Delay before relaunching.
        delay_ms: u32,
    },
    /// Too many failures: stop restarting.
    GiveUp,
}

/// Tracks recent failures of one module.
#[derive(Debug, Default, Clone)]
pub struct RestartPolicy {
    failures: Vec<u64>,
}

impl RestartPolicy {
    /// Record an unexpected exit at `now_ms` (a monotonic clock) and decide.
    pub fn on_unexpected_exit(&mut self, now_ms: u64) -> Decision {
        self.failures
            .retain(|&t| t <= now_ms && now_ms - t < WINDOW_MS);
        self.failures.push(now_ms);
        let n = self.failures.len();
        if n >= MAX_FAILURES {
            return Decision::GiveUp;
        }
        let delay = 1000u32.saturating_mul(1 << (n - 1).min(15));
        Decision::Restart {
            delay_ms: delay.min(MAX_DELAY_MS),
        }
    }

    /// Failures currently inside the window.
    pub fn recent_failures(&self) -> usize {
        self.failures.len()
    }
}

/// Whether an exit code means the module stopped on purpose (no restart).
///
/// 0 covers a requested quit and "already running" (another copy owns the
/// screen); anything else is treated as a crash.
pub fn is_clean_exit(code: u32) -> bool {
    code == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_then_gives_up() {
        let mut p = RestartPolicy::default();
        assert_eq!(
            p.on_unexpected_exit(0),
            Decision::Restart { delay_ms: 1000 }
        );
        assert_eq!(
            p.on_unexpected_exit(10),
            Decision::Restart { delay_ms: 2000 }
        );
        assert_eq!(
            p.on_unexpected_exit(20),
            Decision::Restart { delay_ms: 4000 }
        );
        assert_eq!(
            p.on_unexpected_exit(30),
            Decision::Restart { delay_ms: 8000 }
        );
        assert_eq!(p.on_unexpected_exit(40), Decision::GiveUp);
    }

    #[test]
    fn old_failures_age_out() {
        let mut p = RestartPolicy::default();
        for t in [0, 1, 2, 3] {
            p.on_unexpected_exit(t);
        }
        // Long after the window: counts restart from one.
        assert_eq!(
            p.on_unexpected_exit(WINDOW_MS + 10),
            Decision::Restart { delay_ms: 1000 }
        );
        assert_eq!(p.recent_failures(), 1);
    }

    #[test]
    fn delay_is_capped() {
        let mut p = RestartPolicy::default();
        // Spread failures so they stay in the window but never reach the limit.
        let mut last = Decision::GiveUp;
        for i in 0..4 {
            last = p.on_unexpected_exit(i);
        }
        assert!(matches!(last, Decision::Restart { delay_ms } if delay_ms <= MAX_DELAY_MS));
    }

    #[test]
    fn only_zero_is_clean() {
        assert!(is_clean_exit(0));
        assert!(!is_clean_exit(1));
        assert!(!is_clean_exit(0xC000_0005)); // access violation
    }
}
