//! Core process lifecycle state machine.
//!
//! ```text
//! Starting --started--> Running --stop(reason)--> Stopping --stopped--> Stopped
//!     \------------------stop(reason)---------------^
//! ```
//! Repeated stop requests while stopping are ignored (idempotent), so several
//! shutdown signals arriving together cannot cause errors.

use std::fmt;

/// Lifecycle state of the core process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Loading config and initialising services.
    Starting,
    /// Normal operation.
    Running,
    /// Shutting down for the given reason.
    Stopping(ShutdownReason),
    /// Fully stopped; the process may exit.
    Stopped(ShutdownReason),
}

/// Why the core is shutting down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    /// The user asked WiMac to quit (tray, command, Ctrl+C).
    UserRequest,
    /// The user asked WiMac to restart; a new core is launched after shutdown.
    Restart,
    /// The console window was closed.
    ConsoleClosed,
    /// Windows is signing out, restarting or shutting down.
    SessionEnding,
    /// A test or diagnostic run reached its time limit.
    TimeLimit,
    /// Startup failed.
    StartupFailed,
}

/// Lifecycle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Initialisation finished.
    Started,
    /// Shutdown requested.
    Stop(ShutdownReason),
    /// All services have shut down.
    Stopped,
}

/// An event that is not valid in the current state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidTransition {
    /// State when the event arrived.
    pub from: State,
    /// The rejected event.
    pub event: Event,
}

impl fmt::Display for InvalidTransition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid lifecycle event {:?} in state {:?}",
            self.event, self.from
        )
    }
}

impl std::error::Error for InvalidTransition {}

/// The lifecycle state machine.
#[derive(Debug, Clone)]
pub struct Lifecycle {
    state: State,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl Lifecycle {
    /// A new lifecycle in [`State::Starting`].
    pub fn new() -> Self {
        Self {
            state: State::Starting,
        }
    }

    /// Current state.
    pub fn state(&self) -> State {
        self.state
    }

    /// Apply an event, returning the new state.
    pub fn apply(&mut self, event: Event) -> Result<State, InvalidTransition> {
        use {Event as E, State as S};
        let next = match (self.state, event) {
            (S::Starting, E::Started) => S::Running,
            (S::Starting | S::Running, E::Stop(r)) => S::Stopping(r),
            (S::Stopping(r), E::Stop(_)) => S::Stopping(r),
            (S::Stopping(r), E::Stopped) => S::Stopped(r),
            (from, event) => return Err(InvalidTransition { from, event }),
        };
        self.state = next;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_run() {
        let mut l = Lifecycle::new();
        assert_eq!(l.apply(Event::Started), Ok(State::Running));
        assert_eq!(
            l.apply(Event::Stop(ShutdownReason::UserRequest)),
            Ok(State::Stopping(ShutdownReason::UserRequest))
        );
        assert_eq!(
            l.apply(Event::Stopped),
            Ok(State::Stopped(ShutdownReason::UserRequest))
        );
    }

    #[test]
    fn stop_during_startup() {
        let mut l = Lifecycle::new();
        assert_eq!(
            l.apply(Event::Stop(ShutdownReason::StartupFailed)),
            Ok(State::Stopping(ShutdownReason::StartupFailed))
        );
    }

    #[test]
    fn repeated_stop_keeps_first_reason() {
        let mut l = Lifecycle::new();
        l.apply(Event::Started).expect("start");
        l.apply(Event::Stop(ShutdownReason::SessionEnding))
            .expect("stop");
        assert_eq!(
            l.apply(Event::Stop(ShutdownReason::UserRequest)),
            Ok(State::Stopping(ShutdownReason::SessionEnding))
        );
    }

    #[test]
    fn rejects_invalid_events() {
        let mut l = Lifecycle::new();
        assert!(l.apply(Event::Stopped).is_err());
        l.apply(Event::Started).expect("start");
        assert!(l.apply(Event::Started).is_err());
        assert!(l.apply(Event::Stopped).is_err());
        l.apply(Event::Stop(ShutdownReason::TimeLimit))
            .expect("stop");
        l.apply(Event::Stopped).expect("stopped");
        let err = l
            .apply(Event::Stop(ShutdownReason::UserRequest))
            .expect_err("after stopped");
        assert_eq!(err.from, State::Stopped(ShutdownReason::TimeLimit));
        assert_eq!(l.state(), State::Stopped(ShutdownReason::TimeLimit));
    }
}
