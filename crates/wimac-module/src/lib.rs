//! SDK for WiMac modules (ADR-016).
//!
//! A module is an ordinary executable that WiMac starts with
//! `--wimac-pipe <name>`. It connects, says hello, then shows bar items and
//! receives clicks:
//!
//! ```no_run
//! let m = wimac_module::Module::connect("Example", "1.0", &["bar.item"])?;
//! m.set_item("hello", "Hi", Some("An example item"))?;
//! while let Some(event) = m.next_event() {
//!     match event {
//!         wimac_module::Event::Click(key) => m.set_item(&key, "Clicked", None)?,
//!         wimac_module::Event::Shutdown => break,
//!     }
//! }
//! # Ok::<(), wimac_ipc::IpcError>(())
//! ```
//!
//! `Module` is cheap to clone and can be used from several threads: one
//! thread waiting in `next_event`, another updating items.

#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};

pub use wimac_ipc::{CAP_BAR_ITEM, CAP_ISLAND, CAP_NOTICE, IpcError};
#[cfg(windows)]
use wimac_ipc::{CONTRACT, PIPE_ARG, ToHost, ToModule, pipe::Pipe};

/// Something WiMac told the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A bar item was clicked.
    Click(String),
    /// WiMac is stopping (or the connection closed): exit soon.
    Shutdown,
}

/// Pure: the pipe name from the command line (`--wimac-pipe <name>`).
pub fn pipe_from_args(args: impl IntoIterator<Item = String>) -> Option<String> {
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == wimac_ipc::PIPE_ARG {
            return it.next();
        }
    }
    None
}

/// A connection to WiMac.
#[cfg(windows)]
#[derive(Clone)]
pub struct Module {
    pipe: Arc<Pipe>,
    granted: Arc<Vec<String>>,
    next_id: Arc<AtomicU64>,
}

#[cfg(windows)]
impl Module {
    /// Connect using the pipe name WiMac passed on the command line, say
    /// hello, and wait for WiMac's reply. `capabilities` are requests; the
    /// user decides which are granted (see [`Module::granted`]).
    pub fn connect(name: &str, version: &str, capabilities: &[&str]) -> Result<Self, IpcError> {
        let pipe_name = pipe_from_args(std::env::args().skip(1)).ok_or_else(|| {
            IpcError::Io(format!("not started by WiMac (no {PIPE_ARG} argument)"))
        })?;
        let pipe = Pipe::client(&pipe_name)?;
        pipe.send(
            1,
            &ToHost::Hello {
                contract: CONTRACT,
                name: name.into(),
                version: version.into(),
                capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
            },
        )?;
        let granted = match pipe.read::<ToModule>()?.msg {
            ToModule::Welcome { granted, .. } => granted,
            other => {
                return Err(IpcError::Malformed(format!(
                    "expected welcome, got {other:?}"
                )));
            }
        };
        Ok(Self {
            pipe: Arc::new(pipe),
            granted: Arc::new(granted),
            next_id: Arc::new(AtomicU64::new(2)),
        })
    }

    /// Capabilities the user granted.
    pub fn granted(&self) -> &[String] {
        &self.granted
    }

    /// Whether `capability` was granted.
    pub fn can(&self, capability: &str) -> bool {
        self.granted.iter().any(|g| g == capability)
    }

    fn send(&self, msg: &ToHost) -> Result<(), IpcError> {
        self.pipe
            .send(self.next_id.fetch_add(1, Ordering::Relaxed), msg)
    }

    /// Show or update a bar item (needs `bar.item`): up to 24 characters.
    pub fn set_item(&self, key: &str, text: &str, tooltip: Option<&str>) -> Result<(), IpcError> {
        self.send(&ToHost::ItemSet {
            key: key.into(),
            text: text.into(),
            tooltip: tooltip.map(str::to_string),
        })
    }

    /// Remove a bar item.
    pub fn remove_item(&self, key: &str) -> Result<(), IpcError> {
        self.send(&ToHost::ItemRemove { key: key.into() })
    }

    /// Show a short notice (needs `notice`).
    pub fn notice(&self, text: &str) -> Result<(), IpcError> {
        self.send(&ToHost::Notice { text: text.into() })
    }

    /// Show a live activity in the notch while nothing is playing (needs
    /// `island`): up to 32 characters, e.g. "Focus 18:42".
    pub fn set_activity(&self, text: &str) -> Result<(), IpcError> {
        self.send(&ToHost::ActivitySet { text: text.into() })
    }

    /// Remove the live activity.
    pub fn clear_activity(&self) -> Result<(), IpcError> {
        self.send(&ToHost::ActivityClear)
    }

    /// Wait for the next event. Returns `None` once the connection is gone;
    /// a module should then exit.
    pub fn next_event(&self) -> Option<Event> {
        loop {
            match self.pipe.read::<ToModule>() {
                Ok(env) => match env.msg {
                    ToModule::Click { key } => return Some(Event::Click(key)),
                    ToModule::Shutdown => return Some(Event::Shutdown),
                    // Errors and repeated welcomes are informational.
                    ToModule::Error { .. } | ToModule::Welcome { .. } => continue,
                },
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_name_comes_from_the_argument() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pipe_from_args(args(&["--wimac-pipe", r"\\.\pipe\x"])),
            Some(r"\\.\pipe\x".to_string())
        );
        assert_eq!(pipe_from_args(args(&["--other"])), None);
        assert_eq!(pipe_from_args(args(&["--wimac-pipe"])), None);
    }
}
