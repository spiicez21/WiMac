//! Windows implementations of platform interfaces.

mod display;
mod event;
mod instance;
mod paths;
pub mod taskbar;

pub use display::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
pub use event::{NamedEvent, signal_named_event};
pub use instance::{InstanceGuard, acquire_instance};
pub use paths::local_app_data;
