//! Pure window-tiling geometry: where a window goes for each snap action.
//!
//! All rectangles are physical pixels in virtual-screen coordinates with
//! exclusive right/bottom edges. The work area is the monitor minus the
//! taskbar, the WiMac bar and other app bars.

use wimac_platform::Rect;

/// A snap target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tile {
    /// Left half.
    Left,
    /// Right half.
    Right,
    /// The whole work area.
    Fill,
    /// Centred at 60% of the work area.
    Center,
    /// Top-left quarter.
    TopLeft,
    /// Top-right quarter.
    TopRight,
    /// Bottom-left quarter.
    BottomLeft,
    /// Bottom-right quarter.
    BottomRight,
}

/// Where `tile` places a window inside `work`, leaving `gap` pixels around
/// and between tiles.
pub fn tile_rect(work: Rect, tile: Tile, gap: i32) -> Rect {
    let g = gap.max(0);
    let (l, t, r, b) = (work.left + g, work.top + g, work.right - g, work.bottom - g);
    let mid_x = (work.left + work.right) / 2;
    let mid_y = (work.top + work.bottom) / 2;
    let half = g / 2;
    let rect = |left, top, right, bottom| Rect {
        left,
        top,
        right,
        bottom,
    };
    match tile {
        Tile::Fill => rect(l, t, r, b),
        Tile::Left => rect(l, t, mid_x - half, b),
        Tile::Right => rect(mid_x + (g - half), t, r, b),
        Tile::TopLeft => rect(l, t, mid_x - half, mid_y - half),
        Tile::TopRight => rect(mid_x + (g - half), t, r, mid_y - half),
        Tile::BottomLeft => rect(l, mid_y + (g - half), mid_x - half, b),
        Tile::BottomRight => rect(mid_x + (g - half), mid_y + (g - half), r, b),
        Tile::Center => {
            let w = (work.width() as f32 * 0.6).round() as i32;
            let h = (work.height() as f32 * 0.6).round() as i32;
            let x = work.left + (work.width() as i32 - w) / 2;
            let y = work.top + (work.height() as i32 - h) / 2;
            rect(x, y, x + w, y + h)
        }
    }
}

/// Map `window` from work area `from` to work area `to`, keeping its
/// relative position and size (moving a window to another monitor), and
/// keeping it fully inside `to`.
pub fn move_between(window: Rect, from: Rect, to: Rect) -> Rect {
    // A display that vanished mid-action can report an empty work area:
    // leave the window where it is rather than computing a degenerate rect.
    if to.width() == 0 || to.height() == 0 {
        return window;
    }
    let fx = to.width() as f32 / from.width().max(1) as f32;
    let fy = to.height() as f32 / from.height().max(1) as f32;
    let w = ((window.width() as f32 * fx).round() as i32).clamp(1, to.width() as i32);
    let h = ((window.height() as f32 * fy).round() as i32).clamp(1, to.height() as i32);
    let x = to.left + ((window.left - from.left) as f32 * fx).round() as i32;
    let y = to.top + ((window.top - from.top) as f32 * fy).round() as i32;
    let x = x.clamp(to.left, to.right - w);
    let y = y.clamp(to.top, to.bottom - h);
    Rect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// Grow a desired *visible* rectangle by the window's invisible resize
/// borders, so that the visible edges land exactly on `visible`. `frame` is
/// the window rectangle and `bounds` its visible (DWM extended frame) bounds.
pub fn with_invisible_borders(visible: Rect, frame: Rect, bounds: Rect) -> Rect {
    Rect {
        left: visible.left - (bounds.left - frame.left),
        top: visible.top - (bounds.top - frame.top),
        right: visible.right + (frame.right - bounds.right),
        bottom: visible.bottom + (frame.bottom - bounds.bottom),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn halves_split_the_work_area_with_gaps() {
        let work = r(0, 38, 2560, 1600);
        let (left, right) = (
            tile_rect(work, Tile::Left, 8),
            tile_rect(work, Tile::Right, 8),
        );
        assert_eq!((left.left, left.top, left.bottom), (8, 46, 1592));
        assert_eq!(right.right, 2552);
        assert_eq!(right.left - left.right, 8, "one gap between tiles");
        assert_eq!(left.width(), right.width());
    }

    #[test]
    fn quarters_tile_without_overlap() {
        let work = r(0, 0, 2000, 1000);
        let q = [
            Tile::TopLeft,
            Tile::TopRight,
            Tile::BottomLeft,
            Tile::BottomRight,
        ]
        .map(|t| tile_rect(work, t, 6));
        assert!(q[0].right <= q[1].left && q[0].bottom <= q[2].top);
        assert!(q[3].left >= q[2].right && q[3].top >= q[1].bottom);
        for t in q {
            assert!(t.left >= 0 && t.top >= 0 && t.right <= 2000 && t.bottom <= 1000);
        }
    }

    #[test]
    fn fill_and_center() {
        let work = r(-1920, 0, 0, 1040);
        assert_eq!(tile_rect(work, Tile::Fill, 0), work);
        let c = tile_rect(work, Tile::Center, 0);
        assert_eq!((c.width(), c.height()), (1152, 624));
        assert_eq!(
            c.left - work.left,
            work.right - c.right,
            "horizontally centred"
        );
    }

    #[test]
    fn moving_between_monitors_keeps_proportions_and_stays_inside() {
        let from = r(0, 0, 2000, 1000);
        let to = r(2000, 0, 3000, 500);
        let w = move_between(r(500, 250, 1500, 750), from, to);
        assert_eq!(w, r(2250, 125, 2750, 375));
        // A window hanging off the edge is pulled fully inside.
        let w = move_between(r(1900, 900, 2900, 1400), from, to);
        assert!(w.right <= to.right && w.bottom <= to.bottom);
    }

    #[test]
    fn degenerate_displays_do_not_panic() {
        // A display that vanished mid-action can report an empty work area.
        let empty = r(0, 0, 0, 0);
        let w = r(10, 10, 110, 110);
        let moved = move_between(w, empty, r(0, 0, 1000, 800));
        assert!(moved.width() >= 1 && moved.right <= 1000);
        let _ = move_between(w, r(0, 0, 1000, 800), empty);
        let _ = tile_rect(empty, Tile::Center, 8);
        let _ = tile_rect(empty, Tile::Left, 8);
    }

    #[test]
    fn invisible_borders_are_compensated() {
        // Windows 11: ~7 px invisible borders left/right/bottom, none on top.
        let frame = r(100, 100, 914, 707);
        let bounds = r(107, 100, 907, 700);
        let want = r(0, 0, 800, 600);
        assert_eq!(
            with_invisible_borders(want, frame, bounds),
            r(-7, 0, 807, 607)
        );
    }
}
