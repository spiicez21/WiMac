//! Platform abstraction layer for WiMac.
//!
//! Windows-specific code lives behind small interfaces in this crate so the
//! rest of WiMac stays platform-agnostic and testable.

pub mod display;
pub mod error;

#[cfg(windows)]
pub mod win;

pub use display::{BASE_DPI, DisplayInfo, DisplayProvider, Rect};
pub use error::PlatformError;
