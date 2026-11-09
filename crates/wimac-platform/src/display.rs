//! Platform-neutral display topology model.

use crate::PlatformError;

/// DPI that corresponds to 100% scaling on Windows.
pub const BASE_DPI: u32 = 96;

/// Rectangle in physical (device) pixels, virtual-screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left edge (inclusive).
    pub left: i32,
    /// Top edge (inclusive).
    pub top: i32,
    /// Right edge (exclusive).
    pub right: i32,
    /// Bottom edge (exclusive).
    pub bottom: i32,
}

impl Rect {
    /// Width in pixels; zero for inverted rectangles.
    pub fn width(&self) -> u32 {
        u32::try_from(i64::from(self.right) - i64::from(self.left)).unwrap_or(0)
    }

    /// Height in pixels; zero for inverted rectangles.
    pub fn height(&self) -> u32 {
        u32::try_from(i64::from(self.bottom) - i64::from(self.top)).unwrap_or(0)
    }
}

/// A single attached display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// OS device name (e.g. `\\.\DISPLAY1`). Stable for a session only.
    pub device_name: String,
    /// Full monitor bounds.
    pub bounds: Rect,
    /// Bounds minus the taskbar and other app bars.
    pub work_area: Rect,
    /// Effective DPI used for scaling UI on this monitor.
    pub dpi: u32,
    /// Whether this is the primary display.
    pub is_primary: bool,
}

impl DisplayInfo {
    /// Scale factor relative to 96 DPI (1.0 = 100%).
    pub fn scale_factor(&self) -> f32 {
        self.dpi as f32 / BASE_DPI as f32
    }

    /// Scale as a rounded percentage (e.g. 125).
    pub fn scale_percent(&self) -> u32 {
        (self.dpi * 100 + BASE_DPI / 2) / BASE_DPI
    }

    /// Convert a length in device-independent pixels to physical pixels.
    pub fn to_physical(&self, dips: f32) -> i32 {
        (dips * self.scale_factor()).round() as i32
    }
}

/// Source of display topology, implemented per platform and by test fakes.
pub trait DisplayProvider {
    /// Return all currently attached displays, primary first.
    fn displays(&self) -> Result<Vec<DisplayInfo>, PlatformError>;
}

/// Sort displays so the primary comes first, then left-to-right, top-to-bottom.
pub fn sort_displays(displays: &mut [DisplayInfo]) {
    displays.sort_by_key(|d| (!d.is_primary, d.bounds.left, d.bounds.top));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(dpi: u32, left: i32, primary: bool) -> DisplayInfo {
        let bounds = Rect {
            left,
            top: 0,
            right: left + 1920,
            bottom: 1080,
        };
        DisplayInfo {
            device_name: format!("D{left}"),
            bounds,
            work_area: bounds,
            dpi,
            is_primary: primary,
        }
    }

    #[test]
    fn scale_matches_windows_steps() {
        for (dpi, pct) in [(96, 100), (120, 125), (144, 150), (168, 175), (192, 200)] {
            assert_eq!(display(dpi, 0, true).scale_percent(), pct);
        }
    }

    #[test]
    fn dips_convert_to_physical() {
        assert_eq!(display(120, 0, true).to_physical(32.0), 40);
        assert_eq!(display(168, 0, true).to_physical(1.0), 2);
        assert_eq!(display(96, 0, true).to_physical(28.0), 28);
    }

    #[test]
    fn rect_dimensions_never_negative() {
        let r = Rect {
            left: 10,
            top: 10,
            right: 0,
            bottom: 0,
        };
        assert_eq!((r.width(), r.height()), (0, 0));
        assert_eq!(display(96, -1920, false).bounds.width(), 1920);
    }

    #[test]
    fn sort_puts_primary_first_then_left_to_right() {
        let mut v = vec![
            display(96, 3840, false),
            display(144, 1920, true),
            display(96, -1920, false),
        ];
        sort_displays(&mut v);
        let order: Vec<i32> = v.iter().map(|d| d.bounds.left).collect();
        assert_eq!(order, [1920, -1920, 3840]);
    }
}
