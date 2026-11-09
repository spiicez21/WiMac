//! Windows implementations of platform interfaces.

mod display;
mod instance;
mod paths;

pub use display::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
pub use instance::{InstanceGuard, acquire_instance};
pub use paths::local_app_data;
