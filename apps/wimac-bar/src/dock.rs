//! The dock: a floating strip of pinned apps centred above the bottom edge of
//! the main display. Click an icon to launch the app.
//!
//! It lives in the bar's UI process so it shares the GPU device, icon loader
//! and glass compositor (ADR-012). It never takes focus, does not reserve
//! screen space, and hides while a full-screen app is in front.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use std::time::Instant;
use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    GetWindowRect, IDC_ARROW, KillTimer, LoadCursorW, PostThreadMessageW, RegisterClassExW,
    SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_APP, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, HSTRING, PCWSTR, Result, w};
use windows_numerics::Matrix3x2;

use wimac_config::AutoHide;

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::running::{RunningApp, path_key};
use crate::theme::{self, Mode, Palette};
use crate::uia::BarProvider;

/// Thread message: right-click on dock icon `wParam`; `lParam` packs the
/// menu anchor (screen px): x in the low 16 bits, y in the high 16.
pub const WM_APP_DOCK_MENU: u32 = WM_APP + 10;

/// What a dock icon's menu can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockAction {
    /// Launch a pinned app that is not running.
    Open,
    /// Launch another instance / window of a running app.
    NewWindow,
    /// Add to the pinned apps.
    Pin,
    /// Remove from the pinned apps.
    Unpin,
    /// Ask all of the app's windows to close (WM_CLOSE, like clicking ×).
    Quit,
}

impl DockAction {
    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::NewWindow => "New window",
            Self::Pin => "Pin to Dock",
            Self::Unpin => "Unpin from Dock",
            Self::Quit => "Quit",
        }
    }
}

/// Pure: menu actions for an icon.
pub fn menu_actions(pinned: bool, running: bool) -> Vec<DockAction> {
    let mut v = vec![if running {
        DockAction::NewWindow
    } else {
        DockAction::Open
    }];
    v.push(if pinned {
        DockAction::Unpin
    } else {
        DockAction::Pin
    });
    if running {
        v.push(DockAction::Quit);
    }
    v
}

/// Launch an app by path (executable or shortcut).
///
/// Every launch in WiMac goes through here, so a failure is always reported to
/// the user with a notice (and logged), never only to a console.
pub fn launch_path(name: &str, path: &str) -> bool {
    let wide = HSTRING::from(path);
    // SAFETY: valid wide strings that outlive the call; no owner window.
    let r = unsafe { ShellExecuteW(None, w!("open"), &wide, None, None, SW_SHOWNORMAL) };
    let code = r.0 as isize;
    if code <= 32 {
        eprintln!("wimac-bar: could not launch {path} ({code})");
        crate::notice::report(crate::notice::launch_error_text(name, code));
        return false;
    }
    true
}

/// Thread message: a full-screen app opened (`lParam` != 0) or closed (0).
pub const WM_APP_FULLSCREEN: u32 = WM_APP + 7;
const CLASS_NAME: PCWSTR = w!("WiMacDock");
/// `WM_MOUSELEAVE` (WinUser.h); sent after `TrackMouseEvent(TME_LEAVE)`.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Icon size in DIPs.
const ICON: f32 = 40.0;
/// Padding around the icons.
const PAD: f32 = 10.0;
/// Gap between icons.
const GAP: f32 = 8.0;
/// Distance from the bottom of the work area.
const MARGIN: f32 = 10.0;

/// One dock entry: a pinned app and/or a running one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockItem {
    /// Display name, e.g. "Microsoft Edge".
    pub name: String,
    /// Executable or shortcut path.
    pub path: String,
    /// A window of the running app (`None` = not running).
    pub window: Option<isize>,
}

/// Pure: pinned items get the window of a matching running app; running apps
/// that are not pinned are appended after the pins, in Z-order.
pub fn merge(pinned: Vec<DockItem>, running: &[RunningApp]) -> Vec<DockItem> {
    let mut out = pinned;
    for item in &mut out {
        let key = path_key(&item.path);
        item.window = running
            .iter()
            .find(|r| path_key(&r.path) == key)
            .map(|r| r.window);
    }
    for r in running {
        let key = path_key(&r.path);
        if !out.iter().any(|i| path_key(&i.path) == key) {
            out.push(DockItem {
                name: if crate::apps_index::is_apps_folder_path(&r.path) {
                    crate::apps_index::shell_display_name(&r.path)
                        .unwrap_or_else(|| "App".to_string())
                } else {
                    crate::audio::file_description(&r.path)
                        .unwrap_or_else(|| crate::audio::app_name_from_path(&r.path))
                },
                path: r.path.clone(),
                window: Some(r.window),
            });
        }
    }
    out
}

/// Pure: what decides whether the dock must be rebuilt (paths + running state).
pub fn layout_key(items: &[DockItem]) -> Vec<(String, bool)> {
    items
        .iter()
        .map(|i| (path_key(&i.path), i.window.is_some()))
        .collect()
}

/// Extra width of the separator between pinned and other running apps.
const SEP_W: f32 = 14.0;
/// Hovered icon grows by this fraction.
const MAGNIFY: f32 = 0.12;
/// Hovered icon rises by this many DIPs.
const LIFT: f32 = 3.0;
/// Launch bounce height in DIPs (stays inside the dock's padding).
const BOUNCE_H: f32 = 5.0;
/// Launch bounce duration.
const BOUNCE_MS: f32 = 650.0;
/// Delay before hiding after the pointer leaves.
const HIDE_DELAY_TIMER: usize = 2;
const HIDE_DELAY_MS: u32 = 500;
/// Physical pixels left visible at the screen edge while hidden.
const REVEAL_PX: i32 = 3;

/// Pure: should the dock be hidden right now?
pub fn should_hide(mode: AutoHide, overlapped: bool, pointer_inside: bool) -> bool {
    !pointer_inside
        && match mode {
            AutoHide::Never => false,
            AutoHide::Always => true,
            AutoHide::Smart => overlapped,
        }
}

/// Pure: is the pointer over the dock or the strip between it and the
/// screen edge? Leaving the dock downward must not hide it: the pointer
/// would land on the reveal strip and bring it straight back (flicker).
pub fn in_dock_zone(pt: (i32, i32), left: i32, right: i32, top: i32, screen_bottom: i32) -> bool {
    pt.0 >= left && pt.0 < right && pt.1 >= top && pt.1 <= screen_bottom
}

/// Pure: window top (px) for hide progress `t` (0 = shown, 1 = hidden).
pub fn slide_y(shown_y: i32, hidden_y: i32, t: f32) -> i32 {
    shown_y + ((hidden_y - shown_y) as f32 * t.clamp(0.0, 1.0)).round() as i32
}

/// Pure: the separator sits before icon `pinned` when there are both pinned
/// and unpinned (running) apps.
pub fn separator(n: usize, pinned: usize) -> Option<usize> {
    (pinned > 0 && pinned < n).then_some(pinned)
}

/// Pure: dock size in DIPs for `n` icons, with an optional separator.
pub fn dock_size(n: usize, sep: Option<usize>) -> (f32, f32) {
    let n = n.max(1) as f32;
    let sep_w = if sep.is_some() { SEP_W } else { 0.0 };
    (
        2.0 * PAD + n * ICON + (n - 1.0) * GAP + sep_w,
        2.0 * PAD + ICON,
    )
}

/// Pure: left edge of icon `i` in DIPs.
fn icon_left(i: usize, sep: Option<usize>) -> f32 {
    let shift = if sep.is_some_and(|k| i >= k) {
        SEP_W
    } else {
        0.0
    };
    PAD + i as f32 * (ICON + GAP) + shift
}

/// Pure: which icon is under a point (DIPs). The nearest icon centre wins, so
/// gaps, the separator and the outer padding have no dead zones.
pub fn hit(x: f32, y: f32, n: usize, sep: Option<usize>) -> Option<usize> {
    let (w, h) = dock_size(n, sep);
    if n == 0 || !(0.0..h).contains(&y) || !(0.0..w).contains(&x) {
        return None;
    }
    (0..n).min_by(|&a, &b| {
        let d = |i| (icon_left(i, sep) + ICON / 2.0 - x).abs();
        d(a).total_cmp(&d(b))
    })
}

/// Pure: magnification target (0..=1) of icon `i` for the hovered icon.
pub fn magnify_target(i: usize, hover: Option<usize>) -> f32 {
    match hover.map(|h| h.abs_diff(i)) {
        Some(0) => 1.0,
        Some(1) => 0.35,
        _ => 0.0,
    }
}

/// Pure: launch-bounce height (DIPs) at `elapsed_ms`: two decaying hops.
pub fn bounce_height(elapsed_ms: f32) -> f32 {
    let p = (elapsed_ms / BOUNCE_MS).clamp(0.0, 1.0);
    BOUNCE_H * (std::f32::consts::TAU * p).sin().abs() * (1.0 - p)
}

/// Pure: ease `current` toward `target` by one frame; snaps when close.
#[cfg(test)]
pub fn ease(current: f32, target: f32) -> f32 {
    ease_dt(current, target, 1000.0 / 60.0)
}

/// Pure: [`ease`] for a frame `dt_ms` long, so motion takes the same time at
/// 60, 120 or 144 Hz (30% of the way per 60 Hz frame).
pub fn ease_dt(current: f32, target: f32, dt_ms: f32) -> f32 {
    let k = 1.0 - 0.7f32.powf(dt_ms.clamp(0.0, 100.0) / (1000.0 / 60.0));
    let next = current + (target - current) * k;
    if (next - target).abs() < 0.01 {
        target
    } else {
        next
    }
}

/// Dock slide (auto-hide) duration.
const SLIDE_MS: f32 = 280.0;
/// One-shot timer that finishes a compositor slide.
const SLIDE_TIMER: usize = 5;

/// A slide run by the compositor: hide progress from `from` to `to`.
#[derive(Debug, Clone, Copy)]
struct Slide {
    from: f32,
    to: f32,
    start: Instant,
}

/// Pure: ease-out cubic.
fn ease_out(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

/// Pure: the cubic a compositor animation needs to move `delta` px with
/// ease-out over `secs`: (linear, quadratic, cubic) coefficients.
pub fn ease_out_cubic_coefficients(delta: f32, secs: f32) -> (f32, f32, f32) {
    (
        3.0 * delta / secs,
        -3.0 * delta / secs.powi(2),
        delta / secs.powi(3),
    )
}

/// Pure: top-left (px) of a dock of `size` px centred at the bottom of `work`.
pub fn position(work: wimac_platform::Rect, size: (i32, i32), margin: i32) -> (i32, i32) {
    let x = work.left + (work.right - work.left - size.0) / 2;
    (x, work.bottom - margin - size.1)
}

/// Default pins when the config lists none: common apps that exist.
pub fn default_pins() -> Vec<String> {
    let var = |k: &str, fallback: &str| std::env::var(k).unwrap_or_else(|_| fallback.into());
    let win = var("WINDIR", r"C:\Windows");
    let edge = r"Microsoft\Edge\Application\msedge.exe";
    vec![
        format!(r"{win}\explorer.exe"),
        format!(
            r"{}\{edge}",
            var("ProgramFiles(x86)", r"C:\Program Files (x86)")
        ),
        format!(r"{}\{edge}", var("ProgramFiles", r"C:\Program Files")),
        format!(r"{win}\System32\notepad.exe"),
    ]
}

/// Turn configured paths (or the defaults) into items, skipping missing files
/// and duplicates.
pub fn resolve_items(pinned: &[String], customized: bool) -> Vec<DockItem> {
    let defaults;
    let paths = if pinned.is_empty() && !customized {
        defaults = default_pins();
        &defaults[..]
    } else {
        pinned
    };
    let mut out: Vec<DockItem> = Vec::new();
    for p in paths {
        let name = if crate::apps_index::is_apps_folder_path(p) {
            // Store app or other Apps-folder entry: the shell knows its name.
            match crate::apps_index::shell_display_name(p) {
                Some(n) => n,
                None => continue, // uninstalled
            }
        } else if !Path::new(p).is_file() {
            continue;
        } else {
            crate::audio::file_description(p).unwrap_or_else(|| {
                Path::new(p)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
        };
        if !name.is_empty() && !out.iter().any(|o| o.name == name) {
            out.push(DockItem {
                name,
                path: p.clone(),
                window: None,
            });
        }
    }
    out
}

/// State reachable from the dock's window procedure.
struct DockData {
    gfx: Rc<Gfx>,
    surface: IDCompositionSurface,
    dpi: u32,
    palette: Palette,
    glass: bool,
    items: std::cell::RefCell<Vec<DockItem>>,
    bitmaps: Vec<Option<IWICBitmapSource>>,
    hover: Cell<Option<usize>>,
    tracking: Cell<bool>,
    hwnd: HWND,
    /// Icons before the separator (pinned apps).
    pinned: usize,
    /// Per-icon magnification, 0..=1, eased toward `magnify_target`.
    magnify: std::cell::RefCell<Vec<f32>>,
    /// Per-icon launch time while bouncing.
    bounce: std::cell::RefCell<Vec<Option<std::time::Instant>>>,
    /// Whether the animation timer is running.
    animating: Cell<bool>,
    /// Time of the last animation frame (for time-based easing).
    last_frame: Cell<Option<Instant>>,
    /// The dock's visual: the compositor animates its offset when sliding.
    visual: IDCompositionVisual2,
    /// Window size when not sliding, in px.
    size_px: (i32, i32),
    /// A compositor slide in progress.
    slide: Cell<Option<Slide>>,
    /// Reduced motion: jump straight to end states, no bounce.
    reduced_motion: bool,
    owner_thread: u32,
    auto_hide: AutoHide,
    /// Window left and top (shown / hidden) in px.
    x: i32,
    shown_y: i32,
    hidden_y: i32,
    /// Hide progress: 0 shown, 1 hidden.
    hide_t: Cell<f32>,
    /// A window overlaps the dock (smart mode).
    overlapped: Cell<bool>,
    /// The pointer is over the dock (or its reveal strip).
    inside: Cell<bool>,
    provider: IRawElementProviderSimple,
}

impl DockData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let n = self.items.borrow().len();
        let sep = separator(n, self.pinned);
        let (w, h) = dock_size(n, sep);
        let p = &self.palette;
        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let rr = |l: f32, t: f32, r: f32, b: f32, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let fill = D2D1_COLOR_F {
                a: if self.glass { 0.55 } else { 1.0 },
                ..p.tint
            };
            let half = 0.5 / s;
            dc.FillRoundedRectangle(
                &rr(0.0, 0.0, w, h, 8.0),
                &dc.CreateSolidColorBrush(&fill, None)?,
            );
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 8.0),
                &dc.CreateSolidColorBrush(&p.hairline, None)?,
                1.0 / s,
                None,
            );
            // Separator between pinned and other running apps.
            if let Some(k) = sep {
                let x = (icon_left(k - 1, sep) + ICON + icon_left(k, sep)) / 2.0;
                let line = D2D1_COLOR_F {
                    a: 0.22,
                    ..p.primary
                };
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: x - 0.5 / s,
                        top: PAD + 8.0,
                        right: x + 0.5 / s,
                        bottom: PAD + ICON - 8.0,
                    },
                    &dc.CreateSolidColorBrush(&line, None)?,
                );
            }
            let magnify = self.magnify.borrow().clone();
            let bounces = self.bounce.borrow().clone();
            for (i, bitmap) in self.bitmaps.iter().enumerate() {
                // Grow from the bottom centre; lift on hover or while bouncing.
                let v = magnify.get(i).copied().unwrap_or(0.0);
                let hop = bounces
                    .get(i)
                    .copied()
                    .flatten()
                    .map(|t| bounce_height(t.elapsed().as_secs_f32() * 1000.0))
                    .unwrap_or(0.0);
                let size = ICON * (1.0 + MAGNIFY * v);
                let cx = icon_left(i, sep) + ICON / 2.0;
                let bottom = PAD + ICON - (LIFT * v).max(hop);
                let rect = D2D_RECT_F {
                    left: cx - size / 2.0,
                    top: bottom - size,
                    right: cx + size / 2.0,
                    bottom,
                };
                match bitmap
                    .as_ref()
                    .and_then(|src| dc.CreateBitmapFromWicBitmap(src, None).ok())
                {
                    Some(bmp) => dc.DrawBitmap(
                        &bmp,
                        Some(&rect),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    ),
                    // No icon available: a neutral placeholder tile.
                    None => dc.FillRoundedRectangle(
                        &rr(rect.left, rect.top, rect.right, rect.bottom, 8.0),
                        &dc.CreateSolidColorBrush(&p.secondary, None)?,
                    ),
                }
            }
            // Running indicators: a small dot under each running app's icon.
            let dot = dc.CreateSolidColorBrush(&p.primary, None)?;
            for (i, item) in self.items.borrow().iter().enumerate() {
                if item.window.is_some() {
                    let cx = icon_left(i, sep) + ICON / 2.0;
                    dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: windows_numerics::Vector2 {
                                X: cx,
                                Y: PAD + ICON + PAD / 2.0,
                            },
                            radiusX: 2.0,
                            radiusY: 2.0,
                        },
                        &dot,
                    );
                }
            }
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }

    /// Ask the UI thread to open icon `i`'s menu, anchored above the icon.
    fn request_menu(&self, i: usize) {
        let sep = separator(self.items.borrow().len(), self.pinned);
        let mut wr = windows::Win32::Foundation::RECT::default();
        // SAFETY: valid window and out-pointer.
        let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let cx = wr.left + ((icon_left(i, sep) + ICON / 2.0) * self.scale()).round() as i32;
        let packed = (cx as u16 as isize) | ((wr.top as u16 as isize) << 16);
        // SAFETY: plain message to our own UI thread.
        let _ = unsafe {
            PostThreadMessageW(
                self.owner_thread,
                WM_APP_DOCK_MENU,
                WPARAM(i),
                LPARAM(packed),
            )
        };
    }

    /// Start (or, with reduced motion, finish) the animation toward the
    /// current hover state.
    fn animate(&self) {
        if self.reduced_motion {
            let hover = self.hover.get();
            for (i, v) in self.magnify.borrow_mut().iter_mut().enumerate() {
                *v = magnify_target(i, hover);
            }
            self.hide_t.set(self.hide_target());
            self.place();
            let _ = self.draw();
            return;
        }
        // Hide/show slides run on the compositor, not per frame here.
        self.update_slide();
        if !self.animating.replace(true) {
            self.last_frame.set(None);
            // Display-synced frames until the magnification settles.
            crate::frames::request(self.hwnd);
        }
    }

    /// Start a compositor slide if the hide target changed.
    fn update_slide(&self) {
        let target = self.hide_target();
        let heading = self.slide.get().map(|s| s.to).unwrap_or(self.hide_t.get());
        if target == heading {
            return;
        }
        let from = self
            .slide
            .get()
            .map(|s| self.slide_now(s))
            .unwrap_or(self.hide_t.get());
        if self.start_slide(from, target).is_err() {
            // Compositor animation unavailable: jump.
            self.hide_t.set(target);
            self.place();
        }
    }

    fn slide_now(&self, s: Slide) -> f32 {
        let p = s.start.elapsed().as_secs_f32() * 1000.0 / SLIDE_MS;
        s.from + (s.to - s.from) * ease_out(p)
    }

    /// Hand the slide to the compositor: the window spans the whole travel
    /// for its duration and the visual's offset follows one cubic curve, so
    /// no CPU work happens per frame.
    fn start_slide(&self, from: f32, to: f32) -> windows_core::Result<()> {
        let span = (self.hidden_y - self.shown_y) as f32;
        let secs = SLIDE_MS / 1000.0;
        let delta = (to - from) * span;
        let (l1, l2, l3) = ease_out_cubic_coefficients(delta, secs);
        // SAFETY: our own window and composition objects.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                self.x,
                self.shown_y,
                self.size_px.0,
                self.size_px.1 + span as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let anim = self.gfx.dcomp.CreateAnimation()?;
            anim.AddCubic(0.0, from * span, l1, l2, l3)?;
            anim.End(f64::from(secs), to * span)?;
            self.visual.SetOffsetY(&anim)?;
            self.gfx.commit()?;
            SetTimer(Some(self.hwnd), SLIDE_TIMER, SLIDE_MS as u32 + 20, None);
        }
        self.slide.set(Some(Slide {
            from,
            to,
            start: Instant::now(),
        }));
        Ok(())
    }

    /// The slide ended: park the window at its final place, offset back to 0.
    fn finish_slide(&self) {
        // SAFETY: our own window's timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), SLIDE_TIMER) };
        if let Some(s) = self.slide.take() {
            self.hide_t.set(s.to);
            // SAFETY: our own visual and window.
            unsafe {
                let _ = self.visual.SetOffsetY2(0.0);
                let y = slide_y(self.shown_y, self.hidden_y, s.to);
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    self.x,
                    y,
                    self.size_px.0,
                    self.size_px.1,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = self.gfx.commit();
        }
    }

    /// Advance one frame; returns true when everything has settled.
    fn step(&self) -> bool {
        let hover = self.hover.get();
        let now = Instant::now();
        let dt = self
            .last_frame
            .replace(Some(now))
            .map(|t| now.duration_since(t).as_secs_f32() * 1000.0)
            .unwrap_or(1000.0 / 60.0);
        let mut settled = true;
        for (i, v) in self.magnify.borrow_mut().iter_mut().enumerate() {
            let t = magnify_target(i, hover);
            *v = ease_dt(*v, t, dt);
            settled &= *v == t;
        }
        for b in self.bounce.borrow_mut().iter_mut() {
            if b.is_some_and(|t| t.elapsed().as_secs_f32() * 1000.0 >= BOUNCE_MS) {
                *b = None;
            }
            settled &= b.is_none();
        }
        settled
    }

    fn hide_target(&self) -> f32 {
        if should_hide(self.auto_hide, self.overlapped.get(), self.inside.get()) {
            1.0
        } else {
            0.0
        }
    }

    /// Move the window to the current slide position.
    fn place(&self) {
        let y = slide_y(self.shown_y, self.hidden_y, self.hide_t.get());
        // SAFETY: our own window; only the position changes.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                self.x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    fn launch(&self, i: usize) {
        let Some(item) = self.items.borrow().get(i).cloned() else {
            return;
        };
        if let Some(window) = item.window {
            crate::running::activate(window);
            return;
        }
        if !self.reduced_motion
            && let Some(b) = self.bounce.borrow_mut().get_mut(i)
        {
            *b = Some(std::time::Instant::now());
        }
        if !launch_path(&item.name, &item.path)
            && let Some(b) = self.bounce.borrow_mut().get_mut(i)
        {
            // No bounce for a launch that failed.
            *b = None;
        }
    }
}

/// Register the dock window class once per process.
pub fn register_class(hinst: HINSTANCE) -> Result<()> {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        // SAFETY: loading a stock system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: fully initialised class with a static name.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(windows_core::Error::from_thread());
    }
    Ok(())
}

/// How the dock looks and moves.
#[derive(Debug, Clone, Copy)]
pub struct DockStyle {
    /// Light or dark.
    pub mode: Mode,
    /// Number of leading items that are pinned (separator after them).
    pub pinned: usize,
    /// No animation (Windows "Animation effects" off or config `motion`).
    pub reduced_motion: bool,
    /// Auto-hide behaviour.
    pub auto_hide: AutoHide,
}

/// The dock window. Dropping it destroys the window.
pub struct Dock {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut DockData,
}

impl Dock {
    /// Create the dock on `display` with the given items.
    pub fn new(
        gfx: Rc<Gfx>,
        icons: &Icons,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        items: Vec<DockItem>,
        style: DockStyle,
    ) -> Result<Self> {
        let DockStyle {
            mode,
            pinned,
            reduced_motion,
            auto_hide,
        } = style;
        let s = display.scale_factor();
        let n_items = items.len();
        let (w, h) = dock_size(n_items, separator(n_items, pinned));
        let size = ((w * s).round() as i32, (h * s).round() as i32);
        let (x, y) = position(display.work_area, size, display.to_physical(MARGIN));
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("WiMac dock"),
                WS_POPUP,
                x,
                y,
                size.0,
                size.1,
                None,
                None,
                None,
                None,
            )?
        };
        let dark = BOOL::from(mode == Mode::Dark);
        let corner = DWMWCP_ROUND;
        // SAFETY: pointers to live locals of the stated sizes; failures are cosmetic.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as _,
                size_of::<BOOL>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as _,
                size_of_val(&corner) as u32,
            );
        }
        // SAFETY: valid device/window; non-zero surface size.
        let (target, surface, visual) = unsafe {
            let target = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gfx.dcomp.CreateVisual()?;
            let surface = gfx.dcomp.CreateSurface(
                size.0 as u32,
                size.1 as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            (target, surface, visual)
        };
        let backdrop_target = backdrop.and_then(|b| b.attach(hwnd).ok());
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        let name = Arc::new(Mutex::new(format!("WiMac dock: {}", names.join(", "))));
        let icon_px = (ICON * s).round() as u32;
        let data = Box::into_raw(Box::new(DockData {
            bitmaps: items
                .iter()
                .map(|i| icons.load_shell(&i.path, icon_px))
                .collect(),
            gfx,
            surface,
            dpi: display.dpi,
            palette: theme::palette(mode),
            glass: backdrop_target.is_some(),
            items: std::cell::RefCell::new(items),
            hover: Cell::new(None),
            tracking: Cell::new(false),
            hwnd,
            pinned,
            magnify: std::cell::RefCell::new(vec![0.0; n_items]),
            bounce: std::cell::RefCell::new(vec![None; n_items]),
            animating: Cell::new(false),
            last_frame: Cell::new(None),
            visual: visual.clone(),
            size_px: size,
            slide: Cell::new(None),
            reduced_motion,
            // SAFETY: no preconditions.
            owner_thread: unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
            auto_hide,
            x,
            shown_y: y,
            hidden_y: display.bounds.bottom - REVEAL_PX,
            hide_t: Cell::new(0.0),
            overlapped: Cell::new(false),
            inside: Cell::new(false),
            provider: BarProvider::create(hwnd, name),
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            // Test hook for screenshots: preset the hovered icon.
            if let Some(i) = std::env::var("WIMAC_DOCK_HOVER")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
            {
                (*data).hover.set(Some(i));
                (*data).animate();
            }
            (*data).hide_t.set((*data).hide_target());
            (*data).place();
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // Test hook for screenshots: open icon N's menu at startup.
            if let Some(i) = std::env::var("WIMAC_DOCK_MENU")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
            {
                (*data).request_menu(i);
            }
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
    }

    /// Item `i` and whether it is pinned.
    pub fn item(&self, i: usize) -> Option<(DockItem, bool)> {
        // SAFETY: `data` is valid while the dock lives.
        let d = unsafe { self.data.as_ref() }?;
        let item = d.items.borrow().get(i).cloned()?;
        Some((item, i < d.pinned))
    }

    /// The layout key of the items currently shown.
    pub fn key(&self) -> Vec<(String, bool)> {
        // SAFETY: `data` is valid while the dock lives.
        unsafe { self.data.as_ref() }
            .map(|d| layout_key(&d.items.borrow()))
            .unwrap_or_default()
    }

    /// Update window handles without rebuilding (layout unchanged).
    pub fn set_items_windows(&self, items: &[DockItem]) {
        // SAFETY: `data` is valid while the dock lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            let mut current = d.items.borrow_mut();
            for (c, n) in current.iter_mut().zip(items) {
                c.window = n.window;
            }
        }
    }

    /// Tell the dock whether a window overlaps it (smart auto-hide).
    pub fn set_overlapped(&self, overlapped: bool) {
        // SAFETY: `data` is valid while the dock lives.
        if let Some(d) = unsafe { self.data.as_ref() }
            && d.overlapped.replace(overlapped) != overlapped
        {
            d.animate();
        }
    }

    /// The dock's area when shown (screen px), for the overlap test.
    pub fn shown_rect(&self) -> wimac_platform::Rect {
        // SAFETY: `data` is valid while the dock lives.
        let Some(d) = (unsafe { self.data.as_ref() }) else {
            return wimac_platform::Rect::default();
        };
        let mut r = windows::Win32::Foundation::RECT::default();
        // SAFETY: valid window and out-pointer.
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        wimac_platform::Rect {
            left: r.left,
            top: d.shown_y,
            right: r.right,
            bottom: d.shown_y + d.size_px.1,
        }
    }

    /// Show or hide the dock (hidden while a full-screen app is in front).
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    }
}

impl Drop for Dock {
    fn drop(&mut self) {
        // SAFETY: clear USERDATA before destroying so the wndproc never sees a
        // dangling pointer; disconnect UIA; free the data last.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is 0 or a live DockData owned by the Dock.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DockData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let point = || {
        let s = d.scale();
        (
            (lparam.0 & 0xFFFF) as i16 as f32 / s,
            ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s,
        )
    };
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_MOUSEMOVE => {
            if !d.inside.replace(true) {
                // SAFETY: cancel a pending delayed hide on our own window.
                let _ = unsafe { KillTimer(Some(hwnd), HIDE_DELAY_TIMER) };
                d.animate();
            }
            if !d.tracking.replace(true) {
                // Back over the dock: drop any pending "has it left?" check.
                // SAFETY: our own window's timer.
                let _ = unsafe { KillTimer(Some(hwnd), HIDE_DELAY_TIMER) };
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid struct for our own window; asks for WM_MOUSELEAVE.
                let _ = unsafe { TrackMouseEvent(&mut tme) };
            }
            let (x, y) = point();
            let n = d.items.borrow().len();
            let now = hit(x, y, n, separator(n, d.pinned));
            if d.hover.replace(now) != now {
                d.animate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            d.tracking.set(false);
            if d.hover.take().is_some() {
                d.animate();
            }
            // `inside` stays set until the delayed check below confirms the
            // pointer really left the dock area.
            // Hide again after a short pause, not instantly.
            // SAFETY: a one-shot timer on our own window.
            unsafe { SetTimer(Some(hwnd), HIDE_DELAY_TIMER, HIDE_DELAY_MS, None) };
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            let n = d.items.borrow().len();
            if let Some(i) = hit(x, y, n, separator(n, d.pinned)) {
                d.launch(i);
                d.animate();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = point();
            let n = d.items.borrow().len();
            let sep = separator(n, d.pinned);
            if let Some(i) = hit(x, y, n, sep) {
                d.request_menu(i);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == HIDE_DELAY_TIMER => {
            let mut pt = windows::Win32::Foundation::POINT::default();
            let mut wr = windows::Win32::Foundation::RECT::default();
            // SAFETY: valid out-pointers; our own window.
            let lingering = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
                    && GetWindowRect(hwnd, &mut wr).is_ok()
            } && in_dock_zone(
                (pt.x, pt.y),
                wr.left,
                wr.right,
                d.shown_y,
                d.hidden_y + REVEAL_PX,
            );
            if lingering {
                // Still between the dock and the edge: check again shortly
                // (the timer keeps running only while the pointer stays here).
                return LRESULT(0);
            }
            // SAFETY: our own window's timer.
            let _ = unsafe { KillTimer(Some(hwnd), HIDE_DELAY_TIMER) };
            d.inside.set(false);
            d.animate();
            LRESULT(0)
        }
        crate::frames::WM_APP_FRAME => {
            crate::frames::ack(hwnd);
            let settled = d.step();
            let _ = d.draw();
            if settled {
                crate::frames::release(hwnd);
                d.animating.set(false);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SLIDE_TIMER => {
            d.finish_slide();
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_grows_with_icons() {
        assert_eq!(dock_size(1, None), (60.0, 60.0));
        assert_eq!(
            dock_size(3, None),
            (2.0 * PAD + 3.0 * ICON + 2.0 * GAP, 60.0)
        );
        assert_eq!(dock_size(3, Some(2)).0, dock_size(3, None).0 + SEP_W);
    }

    #[test]
    fn hit_testing_has_no_dead_zones_between_icons() {
        let n = 3;
        assert_eq!(hit(PAD + 1.0, 30.0, n, None), Some(0));
        // Middle of the gap between icons 0 and 1 belongs to icon 1's half.
        assert_eq!(hit(PAD + ICON + GAP / 2.0 + 0.1, 30.0, n, None), Some(1));
        assert_eq!(hit(PAD + ICON + GAP / 2.0 - 0.1, 30.0, n, None), Some(0));
        assert_eq!(hit(dock_size(n, None).0 - 1.0, 30.0, n, None), Some(2));
        assert_eq!(
            hit(1.0, 30.0, n, None),
            Some(0),
            "left padding belongs to icon 0"
        );
        assert_eq!(hit(-1.0, 30.0, n, None), None);
        assert_eq!(hit(5.0, 30.0, 0, None), None);
        assert_eq!(hit(20.0, 61.0, n, None), None);
    }

    #[test]
    fn separator_only_between_pinned_and_unpinned() {
        assert_eq!(separator(3, 3), None, "all pinned");
        assert_eq!(separator(3, 0), None, "nothing pinned");
        assert_eq!(separator(5, 3), Some(3));
        let sep = separator(5, 3);
        assert_eq!(icon_left(3, sep) - icon_left(2, sep), ICON + GAP + SEP_W);
        // The separator gap is split between its neighbours.
        let mid = (icon_left(2, sep) + ICON + icon_left(3, sep)) / 2.0;
        assert_eq!(hit(mid - 1.0, 30.0, 5, sep), Some(2));
        assert_eq!(hit(mid + 1.0, 30.0, 5, sep), Some(3));
    }

    #[test]
    fn magnification_and_bounce_stay_inside_the_dock() {
        assert_eq!(magnify_target(4, Some(4)), 1.0);
        assert_eq!(magnify_target(3, Some(4)), 0.35);
        assert_eq!(magnify_target(1, Some(4)), 0.0);
        assert_eq!(magnify_target(1, None), 0.0);
        // Grown + lifted (or bouncing) icon top never leaves the dock.
        let top = PAD + ICON - LIFT.max(BOUNCE_H) - ICON * (1.0 + MAGNIFY);
        assert!(top >= 0.0, "icon top {top} would be clipped");
        assert_eq!(bounce_height(0.0), 0.0);
        assert_eq!(bounce_height(BOUNCE_MS), 0.0);
        assert!(bounce_height(BOUNCE_MS / 4.0) > 0.0);
    }

    #[test]
    fn pointer_below_the_dock_keeps_it_open() {
        // Dock spans x 100..400, shown from y 950; screen bottom at 1080.
        assert!(
            in_dock_zone((200, 1079), 100, 400, 950, 1080),
            "the gap under the dock"
        );
        assert!(in_dock_zone((200, 960), 100, 400, 950, 1080), "on the dock");
        assert!(
            !in_dock_zone((50, 1079), 100, 400, 950, 1080),
            "beside the dock"
        );
        assert!(
            !in_dock_zone((200, 900), 100, 400, 950, 1080),
            "above the dock"
        );
    }

    #[test]
    fn auto_hide_rules() {
        use AutoHide::*;
        assert!(!should_hide(Never, true, false));
        assert!(should_hide(Always, false, false));
        assert!(!should_hide(Always, false, true), "pointer reveals it");
        assert!(should_hide(Smart, true, false));
        assert!(!should_hide(Smart, false, false), "nothing overlaps");
        assert!(!should_hide(Smart, true, true));
    }

    #[test]
    fn slide_interpolates_and_clamps() {
        assert_eq!(slide_y(1500, 1597, 0.0), 1500);
        assert_eq!(slide_y(1500, 1597, 1.0), 1597);
        assert_eq!(slide_y(1500, 1600, 0.5), 1550);
        assert_eq!(slide_y(1500, 1600, 2.0), 1600);
    }

    #[test]
    fn easing_takes_the_same_time_at_any_refresh_rate() {
        // One 60 Hz frame equals two 120 Hz frames.
        let a = ease_dt(0.0, 1.0, 1000.0 / 60.0);
        let b = ease_dt(ease_dt(0.0, 1.0, 500.0 / 60.0), 1.0, 500.0 / 60.0);
        assert!((a - b).abs() < 1e-4, "{a} vs {b}");
        assert_eq!(ease(0.0, 1.0), a);
    }

    #[test]
    fn slide_curve_lands_on_target_with_zero_speed() {
        let (delta, t) = (100.0f32, 0.28f32);
        let (l1, l2, l3) = ease_out_cubic_coefficients(delta, t);
        let at = |x: f32| l1 * x + l2 * x * x + l3 * x * x * x;
        assert!((at(t) - delta).abs() < 1e-2, "ends at the target");
        let speed_end = l1 + 2.0 * l2 * t + 3.0 * l3 * t * t;
        assert!(speed_end.abs() < 1e-2, "eases out to rest");
        assert!(at(t / 2.0) > delta / 2.0, "front-loaded");
    }

    #[test]
    fn ease_converges_and_snaps() {
        let mut v = 0.0;
        for _ in 0..30 {
            v = ease(v, 1.0);
        }
        assert_eq!(v, 1.0);
    }

    #[test]
    fn positioned_bottom_centre_of_work_area() {
        let work = wimac_platform::Rect {
            left: -1920,
            top: 30,
            right: 0,
            bottom: 1040,
        };
        assert_eq!(position(work, (200, 60), 10), (-1060, 970));
    }

    fn item(path: &str) -> DockItem {
        DockItem {
            name: path.into(),
            path: path.into(),
            window: None,
        }
    }

    #[test]
    fn merge_marks_pins_and_appends_unpinned_running_apps() {
        let pins = vec![item(r"C:\A\app.exe"), item(r"C:\B\edge.exe")];
        let running = vec![
            RunningApp {
                path: r"c:\b\EDGE.exe".into(),
                window: 7,
            },
            RunningApp {
                path: r"C:\C\zeta.exe".into(),
                window: 9,
            },
        ];
        let out = merge(pins, &running);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].window, None, "pinned, not running");
        assert_eq!(
            out[1].window,
            Some(7),
            "pinned + running (case-insensitive)"
        );
        assert_eq!(
            (out[2].path.as_str(), out[2].window),
            (r"C:\C\zeta.exe", Some(9))
        );
    }

    #[test]
    fn layout_key_changes_only_with_set_or_running_state() {
        let mut a = vec![item("x.exe")];
        let k1 = layout_key(&a);
        a[0].window = Some(1);
        let k2 = layout_key(&a);
        a[0].window = Some(2); // different window, same state
        assert_ne!(k1, k2);
        assert_eq!(k2, layout_key(&a));
    }

    #[test]
    fn resolve_skips_missing_files() {
        let items = resolve_items(&[r"Z:\definitely\missing.exe".to_string()], true);
        assert!(items.is_empty());
    }

    #[test]
    fn customised_empty_pins_mean_no_pins() {
        assert!(resolve_items(&[], true).is_empty());
    }

    #[test]
    fn menu_actions_match_state() {
        use DockAction::*;
        assert_eq!(menu_actions(true, false), [Open, Unpin]);
        assert_eq!(menu_actions(true, true), [NewWindow, Unpin, Quit]);
        assert_eq!(menu_actions(false, true), [NewWindow, Pin, Quit]);
    }
}
