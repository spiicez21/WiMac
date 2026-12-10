//! Quick actions from the notch (or the bar clock): right-click for a 5, 10
//! or 25-minute timer, and Focus, which holds island notifications.
//!
//! A running timer counts down in the notch (as a live activity) and ends
//! with a "Timer done" card and the system sound. Focus is on while the user
//! turns it on here, or while Windows' Do Not Disturb is on; a moon shows in
//! the notch and new notifications aren't popped up (Windows still keeps
//! them in its notification centre).

/// Timer lengths offered, in minutes.
pub const TIMER_MINUTES: [u32; 3] = [5, 10, 25];

/// `MenuSpec::tag` for the quick-actions menu (the dock uses item indexes).
pub const MENU_TAG: usize = usize::MAX;

/// What a quick-actions menu row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    /// Start (or restart) a timer of this many minutes.
    Timer(u32),
    /// Stop the running timer.
    CancelTimer,
    /// Turn WiMac's Focus on.
    FocusOn,
    /// Turn WiMac's Focus off.
    FocusOff,
}

/// Pure: the menu rows for the current state.
pub fn menu(timer_running: bool, focus_on: bool) -> Vec<(String, QuickAction)> {
    let mut rows: Vec<(String, QuickAction)> = TIMER_MINUTES
        .iter()
        .map(|&m| (format!("{m}-minute timer"), QuickAction::Timer(m)))
        .collect();
    if timer_running {
        rows.push(("Cancel timer".into(), QuickAction::CancelTimer));
    }
    rows.push(if focus_on {
        ("Turn off Focus".into(), QuickAction::FocusOff)
    } else {
        ("Focus: hold notifications".into(), QuickAction::FocusOn)
    });
    rows
}

/// Pure: the countdown text for the notch, e.g. "Timer 04:59".
pub fn countdown(left_secs: u64) -> String {
    format!("Timer {:02}:{:02}", left_secs / 60, left_secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_offers_timers_cancel_and_focus() {
        let m = menu(false, false);
        assert_eq!(m.len(), 4);
        assert_eq!(m[0].1, QuickAction::Timer(5));
        assert_eq!(m[3].1, QuickAction::FocusOn);
        let m = menu(true, true);
        assert!(m.iter().any(|r| r.1 == QuickAction::CancelTimer));
        assert_eq!(m.last().map(|r| r.1), Some(QuickAction::FocusOff));
    }

    #[test]
    fn countdown_formats_minutes_and_seconds() {
        assert_eq!(countdown(299), "Timer 04:59");
        assert_eq!(countdown(25 * 60), "Timer 25:00");
        assert_eq!(countdown(0), "Timer 00:00");
        assert!(countdown(99 * 60).chars().count() <= 32);
    }
}
