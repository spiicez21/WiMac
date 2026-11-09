//! Integration test against the real display topology (Windows only).
#![cfg(windows)]

use wimac_platform::win::{Win32DisplayProvider, enable_per_monitor_dpi_awareness};
use wimac_platform::{BASE_DPI, DisplayProvider};

#[test]
fn enumerates_at_least_one_sane_display() {
    let _ = enable_per_monitor_dpi_awareness();
    let displays = Win32DisplayProvider
        .displays()
        .expect("enumeration succeeds");
    assert!(!displays.is_empty());
    assert_eq!(displays.iter().filter(|d| d.is_primary).count(), 1);
    assert!(displays[0].is_primary, "primary is sorted first");
    for d in &displays {
        assert!(d.dpi >= BASE_DPI, "{d:?}");
        assert!(d.bounds.width() > 0 && d.bounds.height() > 0, "{d:?}");
        assert!(d.work_area.width() <= d.bounds.width(), "{d:?}");
        eprintln!(
            "{} {}x{} @ {}%",
            d.device_name,
            d.bounds.width(),
            d.bounds.height(),
            d.scale_percent()
        );
    }
}
