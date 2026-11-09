//! Windows implementations of platform interfaces.

mod display;

pub use display::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
