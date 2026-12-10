//! Sample WiMac module: a Pomodoro timer in the bar.
//!
//! Shows "Focus 25:00". Click to start or pause; when a session ends it
//! switches between 25-minute focus and 5-minute break sessions, with a
//! notice if WiMac granted `notice`. It ticks once a second only while
//! running.
//!
//! Enable it in `%LOCALAPPDATA%\WiMac\config.toml`:
//!
//! ```toml
//! [[module]]
//! id = "pomodoro"
//! path = 'C:\Users\you\AppData\Local\Programs\WiMac\wimac-pomodoro.exe'
//! enabled = true
//! capabilities = ["bar.item", "notice"]
//! ```
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::time::Duration;

/// Focus and break lengths.
const FOCUS: u32 = 25 * 60;
const BREAK: u32 = 5 * 60;

/// Timer state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Timer {
    focus: bool,
    left: u32,
    running: bool,
}

impl Timer {
    fn new() -> Self {
        Self {
            focus: true,
            left: FOCUS,
            running: false,
        }
    }

    /// Pure: bar text, e.g. "Focus 24:59" or "Break 05:00 ⏸".
    fn text(&self) -> String {
        let label = if self.focus { "Focus" } else { "Break" };
        let pause = if self.running { "" } else { " ⏸" };
        format!("{label} {:02}:{:02}{pause}", self.left / 60, self.left % 60)
    }

    /// Pure: advance one second; returns true when a session just ended.
    fn tick(&mut self) -> bool {
        if !self.running {
            return false;
        }
        self.left = self.left.saturating_sub(1);
        if self.left == 0 {
            self.focus = !self.focus;
            self.left = if self.focus { FOCUS } else { BREAK };
            self.running = false;
            return true;
        }
        false
    }
}

#[cfg(windows)]
fn main() {
    use std::sync::{Arc, Mutex};
    use wimac_module::{CAP_BAR_ITEM, CAP_ISLAND, CAP_NOTICE, Event, Module};

    let Ok(m) = Module::connect(
        "Pomodoro",
        env!("CARGO_PKG_VERSION"),
        &[CAP_BAR_ITEM, CAP_NOTICE, CAP_ISLAND],
    ) else {
        // Not started by WiMac, or WiMac went away: nothing to do.
        return;
    };
    if !m.can(CAP_BAR_ITEM) {
        return;
    }
    let tip = "Pomodoro: click to start or pause";
    let timer = Arc::new(Mutex::new(Timer::new()));
    // The bar item always; the notch too while a session runs (if allowed).
    let show = |t: &Timer| -> Result<(), wimac_module::IpcError> {
        m.set_item("timer", &t.text(), Some(tip))?;
        if m.can(CAP_ISLAND) {
            if t.running {
                m.set_activity(&t.text())?;
            } else {
                m.clear_activity()?;
            }
        }
        Ok(())
    };
    if show(&Timer::new()).is_err() {
        return;
    }
    // Ticker: sleeps a second at a time and only updates while running.
    {
        let (m, timer) = (m.clone(), timer.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let (snapshot, ended) = {
                    let mut t = timer.lock().unwrap_or_else(|p| p.into_inner());
                    if !t.running {
                        continue;
                    }
                    let ended = t.tick();
                    (*t, ended)
                };
                if m.set_item("timer", &snapshot.text(), Some(tip)).is_err() {
                    return;
                }
                if m.can(CAP_ISLAND) {
                    let r = if snapshot.running {
                        m.set_activity(&snapshot.text())
                    } else {
                        m.clear_activity()
                    };
                    if r.is_err() {
                        return;
                    }
                }
                if ended && m.can(CAP_NOTICE) {
                    let msg = if snapshot.focus {
                        "Break over. Ready to focus?"
                    } else {
                        "Focus session done. Take a 5-minute break."
                    };
                    let _ = m.notice(msg);
                }
            }
        });
    }
    while let Some(event) = m.next_event() {
        match event {
            Event::Click(_) => {
                let snapshot = {
                    let mut t = timer.lock().unwrap_or_else(|p| p.into_inner());
                    t.running = !t.running;
                    *t
                };
                if show(&snapshot).is_err() {
                    break;
                }
            }
            Event::Shutdown => break,
        }
    }
}

#[cfg(not(windows))]
fn main() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_down_and_switches_sessions() {
        let mut t = Timer::new();
        assert_eq!(t.text(), "Focus 25:00 ⏸");
        assert!(!t.tick(), "paused: nothing happens");
        t.running = true;
        assert!(!t.tick());
        assert_eq!(t.text(), "Focus 24:59");
        t.left = 1;
        assert!(t.tick(), "session ended");
        assert!(!t.focus && t.left == BREAK && !t.running);
        assert!(t.text().chars().count() <= 24, "fits the bar item limit");
    }
}
