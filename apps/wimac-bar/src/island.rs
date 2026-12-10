//! The media island: a black pill centred in the top bar showing what's
//! playing, which morphs into a now-playing card (album art, title, artist,
//! previous / play-pause / next) when the pointer is over it.
//!
//! Animation: the pill's width, height and corner radius ease together
//! (ease-out cubic, [`MORPH_MS`]) while the compact and expanded contents
//! cross-fade. A frame timer runs only during the morph; reduced motion jumps
//! straight to the end state. The window is sized for the expanded card but
//! its region is clipped to the current pill every frame, so clicks outside
//! the pill reach the bar and windows below.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_HAND,
    KillTimer, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::media::{Media, MediaCommand, NowPlaying};
use crate::uia::BarProvider;

const CLASS_NAME: PCWSTR = w!("WiMacIsland");
/// `WM_MOUSELEAVE` (WinUser.h); sent after `TrackMouseEvent(TME_LEAVE)`.
const WM_MOUSELEAVE: u32 = 0x02A3;
const COLLAPSE_TIMER: usize = 2;
/// Morph duration.
pub const MORPH_MS: f32 = 260.0;
/// Pause before collapsing after the pointer leaves.
const COLLAPSE_DELAY_MS: u32 = 300;

/// Collapsed pill (fits inside the 30 DIP bar).
const COLLAPSED: (f32, f32) = (232.0, 26.0);
/// Expanded now-playing card.
const EXPANDED: (f32, f32) = (380.0, 112.0);
/// The island hangs from the screen's top edge, like a notch.
const TOP_GAP: f32 = 0.0;
/// Window width: room for the player and a notification side by side.
const WINDOW_W: f32 = 720.0;
/// The notch while it shows a notification, and its bottom corner radius.
const NOTIF: (f32, f32) = (360.0, 64.0);
const NOTIF_R: f32 = 20.0;
/// Outward flare where the notch meets the screen's top edge (macOS style).
pub const EAR: f32 = 7.0;
const NOTIF_TIMER: usize = 3;
/// Progress-bar tick, only while the card is open and playing.
const PROGRESS_TIMER: usize = 4;
/// Track-change pulse duration.
pub const PULSE_MS: f32 = 420.0;

/// Pure: pulse swell (0..=1..=0) at progress `p`; 0 outside 0..1.
pub fn pulse(p: f32) -> f32 {
    if (0.0..1.0).contains(&p) {
        (std::f32::consts::PI * p).sin()
    } else {
        0.0
    }
}

/// Pure: progress fraction for a position and duration (0 when unknown).
pub fn progress(position_ms: u64, duration_ms: u64) -> f32 {
    if duration_ms == 0 {
        0.0
    } else {
        (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
    }
}
/// How long a notification stays.
pub const NOTIF_MS: u32 = 5000;

/// The notch on screen: `(left, width, height)` in DIPs.
type Span = (f32, f32, f32);

/// Pure: the one notch's size and bottom radius, blending the base state
/// `(w, h, r)` (the player, a live activity, or nothing) into a card
/// (`NOTIF_CARD` for notifications, `HUD_CARD` for quick status) by `n`.
pub fn notch(base: Option<(f32, f32, f32)>, n: f32, card: (f32, f32, f32)) -> (f32, f32, f32) {
    let n = n.clamp(0.0, 1.0);
    // With nothing showing, the notch grows out of a small stub.
    let (w, h, r) = base.unwrap_or(STUB);
    let lerp = |a: f32, b: f32| a + (b - a) * n;
    (lerp(w, card.0), lerp(h, card.1), lerp(r, card.2))
}

/// Notification card size and radius.
pub const NOTIF_CARD: (f32, f32, f32) = (NOTIF.0, NOTIF.1, NOTIF_R);
/// Quick-status (HUD) card: volume, charging, battery.
pub const HUD_CARD: (f32, f32, f32) = (280.0, 40.0, 16.0);
/// How long a HUD card stays.
pub const HUD_MS: u32 = 1600;
/// Thread message: open the quick-actions menu; `lParam` = anchor (x, y)
/// in screen px, the bottom centre of the notch or the clock.
pub const WM_APP_ISLAND_MENU: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 27;

/// The notch with nothing but a privacy dot.
const STUB: (f32, f32, f32) = (96.0, 26.0, 10.0);
/// The notch showing a module's live activity.
const LIVE: (f32, f32, f32) = (200.0, 26.0, 10.0);

/// A quick status card (volume, charging, low battery).
#[derive(Debug, Clone, PartialEq)]
pub struct Hud {
    /// Segoe Fluent Icons glyph.
    pub glyph: char,
    /// Short label, e.g. "Volume" or "Charging".
    pub label: String,
    /// Optional level 0..=1 drawn as a bar.
    pub level: Option<f32>,
    /// Accent for the glyph and bar (0xRRGGBB).
    pub tint: u32,
}

/// Pure: the HUD for a volume change.
pub fn volume_hud(level: f32, muted: bool) -> Hud {
    let glyph = if muted || level <= 0.0 {
        '\u{E74F}'
    } else if level < 0.34 {
        '\u{E993}'
    } else if level < 0.67 {
        '\u{E994}'
    } else {
        '\u{E995}'
    };
    Hud {
        glyph,
        label: if muted {
            "Muted".into()
        } else {
            format!("{}%", (level * 100.0).round() as u32)
        },
        level: Some(if muted { 0.0 } else { level.clamp(0.0, 1.0) }),
        tint: 0xFFFFFF,
    }
}

/// Pure: the HUD for a battery change from `prev` to `now` (percent,
/// charging), if it deserves one: plugging in, or dropping below 15% or 5%.
pub fn battery_hud(prev: Option<(u8, bool)>, now: Option<(u8, bool)>) -> Option<Hud> {
    let ((pp, pc), (np, nc)) = (prev?, now?);
    if nc && !pc {
        return Some(Hud {
            glyph: '\u{E83E}',
            label: format!("Charging · {np}%"),
            level: Some(f32::from(np) / 100.0),
            tint: 0x3FB950,
        });
    }
    let crossed = |limit: u8| !nc && pp >= limit && np < limit;
    if crossed(5) || crossed(15) {
        return Some(Hud {
            glyph: '\u{E850}',
            label: format!("Low battery · {np}%"),
            level: Some(f32::from(np) / 100.0),
            tint: if np < 5 { 0xF0524F } else { 0xE3A008 },
        });
    }
    None
}

/// Pure: left edge that centres a notch of width `w` in the window.
pub fn centred(w: f32) -> f32 {
    (WINDOW_W - w) / 2.0
}

const GLYPH_PREV: char = '\u{E892}';
const GLYPH_NEXT: char = '\u{E893}';
const GLYPH_PLAY: char = '\u{E768}';
const GLYPH_PAUSE: char = '\u{E769}';

/// Pure: ease-out cubic on 0..=1.
pub fn ease_out_cubic(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    1.0 - (1.0 - p).powi(3)
}

/// Pure: pill size and corner radius (DIPs) at morph progress `t`.
pub fn pill(t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    let (w, h) = (lerp(COLLAPSED.0, EXPANDED.0), lerp(COLLAPSED.1, EXPANDED.1));
    // Soft macOS-notch corners when collapsed, a 24 DIP card when expanded.
    (w, h, lerp(10.0, 24.0))
}

/// Pure: opacity of the compact (`expanded = false`) or expanded contents.
pub fn content_alpha(t: f32, expanded: bool) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if expanded {
        ((t - 0.5) * 2.0).clamp(0.0, 1.0)
    } else {
        (1.0 - t * 2.0).clamp(0.0, 1.0)
    }
}

/// Expanded artwork height (DIPs).
const ART_H: f32 = 72.0;

/// Pure: expanded artwork frame width for an image aspect (width / height):
/// square for music, up to 16:9 for video thumbnails.
pub fn art_frame_width(aspect: f32) -> f32 {
    if !aspect.is_finite() || aspect <= 0.0 {
        return ART_H;
    }
    (ART_H * aspect).clamp(ART_H, ART_H * 16.0 / 9.0)
}

/// Pure: source rectangle (image pixels) that fills `dest` without
/// distortion, cropping the overflow equally from both sides ("cover").
pub fn cover_source(image: (f32, f32), dest: (f32, f32)) -> (f32, f32, f32, f32) {
    let (iw, ih) = image;
    let (dw, dh) = dest;
    if iw <= 0.0 || ih <= 0.0 || dw <= 0.0 || dh <= 0.0 {
        return (0.0, 0.0, iw.max(0.0), ih.max(0.0));
    }
    let want = dw / dh;
    if iw / ih > want {
        let w = ih * want;
        let x = (iw - w) / 2.0;
        (x, 0.0, x + w, ih)
    } else {
        let h = iw / want;
        let y = (ih - h) / 2.0;
        (0.0, y, iw, y + h)
    }
}

/// Pure: control hit rectangles (DIPs, window space) in the expanded card:
/// previous, play/pause, next, for an artwork frame `art_w` wide.
pub fn control_rects(art_w: f32) -> [(f32, f32, f32, f32); 3] {
    // Expanded card spans the whole window: art (20 + art_w) then a 16 DIP gap.
    let left = 20.0 + art_w + 16.0;
    let y = TOP_GAP + 66.0;
    let r = |i: f32| (left + i * 44.0, y, left + i * 44.0 + 36.0, y + 32.0);
    [r(0.0), r(1.0), r(2.0)]
}

/// The notch outline: a flat top along the screen edge with outward
/// quarter-circle "ears" of [`EAR`], straight sides, and bottom corners of
/// radius `r` (clamped to fit).
fn notch_geometry(
    factory: &windows::Win32::Graphics::Direct2D::ID2D1Factory,
    left: f32,
    top: f32,
    w: f32,
    h: f32,
    r: f32,
) -> Result<windows::Win32::Graphics::Direct2D::ID2D1PathGeometry> {
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D_SIZE_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_SWEEP_DIRECTION,
        D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
    };
    let r = r.min(h - EAR).min(w / 2.0).max(0.0);
    let (right, bottom) = (left + w, top + h);
    let v = |x: f32, y: f32| Vector2 { X: x, Y: y };
    let arc = |x: f32, y: f32, rad: f32, dir: D2D1_SWEEP_DIRECTION| D2D1_ARC_SEGMENT {
        point: v(x, y),
        size: D2D_SIZE_F {
            width: rad,
            height: rad,
        },
        rotationAngle: 0.0,
        sweepDirection: dir,
        arcSize: D2D1_ARC_SIZE_SMALL,
    };
    // SAFETY: a fresh path geometry and its sink, closed before returning.
    unsafe {
        let geom = factory.CreatePathGeometry()?;
        let sink = geom.Open()?;
        sink.BeginFigure(v(left - EAR, top), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddArc(&arc(left, top + EAR, EAR, D2D1_SWEEP_DIRECTION_CLOCKWISE));
        sink.AddLine(v(left, bottom - r));
        sink.AddArc(&arc(
            left + r,
            bottom,
            r,
            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
        ));
        sink.AddLine(v(right - r, bottom));
        sink.AddArc(&arc(
            right,
            bottom - r,
            r,
            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE,
        ));
        sink.AddLine(v(right, top + EAR));
        sink.AddArc(&arc(right + EAR, top, EAR, D2D1_SWEEP_DIRECTION_CLOCKWISE));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(geom)
    }
}

struct IslandData {
    gfx: Rc<Gfx>,
    icons: Rc<Icons>,
    media: Rc<Media>,
    surface: IDCompositionSurface,
    hwnd: HWND,
    dpi: u32,
    reduced_motion: bool,
    now: RefCell<Option<NowPlaying>>,
    art: RefCell<Option<IWICBitmapSource>>,
    /// Artwork width / height (1 when unknown).
    art_aspect: Cell<f32>,
    /// Icon of the app playing (Spotify, browser, …).
    badge: RefCell<Option<IWICBitmapSource>>,
    /// Morph progress 0 (pill) ..= 1 (card), and the current animation.
    t: Cell<f32>,
    from: Cell<f32>,
    started: Cell<Option<Instant>>,
    hover: Cell<bool>,
    tracking: Cell<bool>,
    /// Notification shown beside (or instead of) the player.
    notif: RefCell<Option<crate::notify::Notif>>,
    /// Quick status card in the notification slot (volume, battery).
    hud: RefCell<Option<Hud>>,
    /// A module's live activity text, shown when nothing is playing.
    live: RefCell<Option<String>>,
    /// Microphone / camera in use (privacy dots).
    privacy: Cell<(bool, bool)>,
    /// Focus is on (moon).
    focus: Cell<bool>,
    /// Liquid-glass rim light (custom shader) on the notch.
    glass: Cell<bool>,
    /// When the island was created: the clock for the breathing glow.
    born: Instant,
    notif_icon: RefCell<Option<IWICBitmapSource>>,
    /// Notification show progress 0..=1 and its animation.
    n_t: Cell<f32>,
    n_from: Cell<f32>,
    n_started: Cell<Option<Instant>>,
    n_show: Cell<bool>,
    /// Track-change pulse start.
    pulse_started: Cell<Option<Instant>>,
    name: Arc<Mutex<String>>,
    provider: IRawElementProviderSimple,
}

impl IslandData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn target(&self) -> f32 {
        if self.hover.get() { 1.0 } else { 0.0 }
    }

    fn ensure_timer(&self, was_running: bool) {
        if !was_running {
            // Display-synced frames until the animation settles.
            crate::frames::request(self.hwnd);
        }
    }

    fn running(&self) -> bool {
        self.started.get().is_some()
            || self.n_started.get().is_some()
            || self.pulse_started.get().is_some()
    }

    /// Pill size including the track-change swell.
    fn pill_now(&self) -> (f32, f32, f32) {
        let (w, h, r) = pill(self.t.get());
        let p = self
            .pulse_started
            .get()
            .map(|t| pulse(t.elapsed().as_secs_f32() * 1000.0 / PULSE_MS))
            .unwrap_or(0.0);
        (w + 14.0 * p, h + 3.0 * p, r)
    }

    /// Keep the progress tick running only while the card is open and playing.
    fn update_progress_timer(&self) {
        let playing = self
            .now
            .borrow()
            .as_ref()
            .is_some_and(|n| n.playing && n.duration_ms > 0);
        // SAFETY: our own window's timer.
        unsafe {
            if playing && self.t.get() > 0.99 {
                SetTimer(Some(self.hwnd), PROGRESS_TIMER, 1000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), PROGRESS_TIMER);
            }
        }
    }

    /// Start morphing the player toward the hover state.
    fn morph(&self) {
        if self.reduced_motion {
            self.t.set(self.target());
            self.apply();
            return;
        }
        let was = self.running();
        self.from.set(self.t.get());
        self.started.set(Some(Instant::now()));
        self.ensure_timer(was);
    }

    /// Start showing or hiding the notification pill.
    fn notif_morph(&self) {
        let to = if self.n_show.get() { 1.0 } else { 0.0 };
        if self.reduced_motion {
            self.n_t.set(to);
            if to == 0.0 {
                *self.notif.borrow_mut() = None;
                *self.hud.borrow_mut() = None;
            }
            self.refresh_visibility();
            self.apply();
            return;
        }
        let was = self.running();
        self.n_from.set(self.n_t.get());
        self.n_started.set(Some(Instant::now()));
        self.refresh_visibility();
        self.ensure_timer(was);
    }

    /// Advance both animations; returns true when everything has settled.
    fn step(&self) -> bool {
        let mut done = true;
        if let Some(start) = self.started.get() {
            let p = start.elapsed().as_secs_f32() * 1000.0 / MORPH_MS;
            let (from, to) = (self.from.get(), self.target());
            self.t.set(from + (to - from) * ease_out_cubic(p));
            if p >= 1.0 {
                self.t.set(to);
                self.started.set(None);
            } else {
                done = false;
            }
        }
        if let Some(start) = self.pulse_started.get() {
            if start.elapsed().as_secs_f32() * 1000.0 >= PULSE_MS {
                self.pulse_started.set(None);
            } else {
                done = false;
            }
        }
        if let Some(start) = self.n_started.get() {
            let p = start.elapsed().as_secs_f32() * 1000.0 / MORPH_MS;
            let to = if self.n_show.get() { 1.0 } else { 0.0 };
            let from = self.n_from.get();
            self.n_t.set(from + (to - from) * ease_out_cubic(p));
            if p >= 1.0 {
                self.n_t.set(to);
                self.n_started.set(None);
                if to == 0.0 {
                    *self.notif.borrow_mut() = None;
                    *self.hud.borrow_mut() = None;
                    self.refresh_visibility();
                }
            } else {
                done = false;
            }
        }
        // The album glow breathes while the expanded player is hovered.
        if self.breathing() {
            done = false;
        }
        self.apply();
        if done {
            self.update_progress_timer();
        }
        done
    }

    /// The expanded player is open, playing and hovered, with glass on.
    fn breathing(&self) -> bool {
        self.glass.get()
            && !self.reduced_motion
            && self.hover.get()
            && self.t.get() > 0.99
            && self.now.borrow().as_ref().is_some_and(|n| n.playing)
    }

    /// Glow scale: a slow 4% swell while breathing, else 1.
    fn breath(&self) -> f32 {
        if self.breathing() {
            1.0 + 0.04 * (self.born.elapsed().as_secs_f32() * 1.6).sin()
        } else {
            1.0
        }
    }

    /// The liquid-glass rim: the notch's coverage drawn into a command list
    /// and run through the custom shader, then blended over the notch. A
    /// sheen sweeps across while the notch morphs or pulses.
    fn draw_rim(
        &self,
        dc: &ID2D1DeviceContext,
        geom: &windows::Win32::Graphics::Direct2D::ID2D1PathGeometry,
        (offset_x, s): (f32, f32),
        left: f32,
        w: f32,
    ) -> Result<()> {
        let Some(effect) = crate::shader::create(dc) else {
            return Ok(());
        };
        // Sheen progress: the morph, else a track-change pulse.
        let sweep = if self.reduced_motion {
            None
        } else if let Some(start) = self.started.get() {
            Some(start.elapsed().as_secs_f32() * 1000.0 / MORPH_MS)
        } else {
            self.pulse_started
                .get()
                .map(|t| t.elapsed().as_secs_f32() * 1000.0 / PULSE_MS)
        };
        let (sheen, phase) = match sweep {
            Some(p) => (
                1.0,
                crate::shader::sheen_phase(
                    p,
                    left * s + offset_x,
                    (left + w) * s + offset_x,
                    60.0 * s,
                ),
            ),
            None => (0.0, 0.0),
        };
        crate::shader::set_params(1.0, sheen, phase, 60.0 * s);
        // SAFETY: paired SetTarget calls inside the caller's BeginDraw; the
        // command list is closed before use.
        unsafe {
            let list = dc.CreateCommandList()?;
            let previous = dc.GetTarget()?;
            let mut transform = Matrix3x2::default();
            dc.GetTransform(&mut transform);
            dc.SetTarget(&list);
            let white = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )?;
            dc.FillGeometry(geom, &white, None);
            dc.SetTarget(&previous);
            list.Close()?;
            effect.SetInput(0, &list, true);
            // The list was recorded with the current transform; draw it 1:1.
            dc.SetTransform(&Matrix3x2::identity());
            dc.DrawImage(
                &effect.GetOutput()?,
                None,
                None,
                windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR,
                windows::Win32::Graphics::Direct2D::Common::D2D1_COMPOSITE_MODE_SOURCE_OVER,
            );
            dc.SetTransform(&transform);
        }
        Ok(())
    }

    /// Show the window while something plays or a notification is up.
    fn refresh_visibility(&self) {
        let (mic, cam) = self.privacy.get();
        let visible = self.now.borrow().is_some()
            || self.notif.borrow().is_some()
            || self.hud.borrow().is_some()
            || self.live.borrow().is_some()
            || self.focus.get()
            || mic
            || cam;
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
    }

    /// Notification progress: how far the notch has turned into the
    /// notification card.
    fn notif_visible(&self) -> f32 {
        if self.notif.borrow().is_none() && self.hud.borrow().is_none() {
            return 0.0;
        }
        self.n_t.get()
    }

    /// The one notch (DIPs) and its bottom radius, or `None` when hidden.
    fn notch_now(&self) -> Option<(f32, f32, f32, f32)> {
        let has_player = self.now.borrow().is_some();
        let has_live = self.live.borrow().is_some();
        let (mic, cam) = self.privacy.get();
        let focus = self.focus.get();
        let nv = self.notif_visible();
        if !has_player && !has_live && !mic && !cam && !focus && nv <= 0.0 {
            return None;
        }
        let base = if has_player {
            self.pill_now()
        } else if has_live {
            LIVE
        } else {
            STUB
        };
        let card = if self.hud.borrow().is_some() {
            HUD_CARD
        } else {
            NOTIF_CARD
        };
        let (w, h, r) = notch(Some(base), nv, card);
        Some((centred(w), w, h, r))
    }

    /// Player and notification spans: both are the same notch now.
    fn rects(&self) -> (Option<Span>, Option<Span>) {
        let Some((l, w, h, _)) = self.notch_now() else {
            return (None, None);
        };
        let has_player = self.now.borrow().is_some();
        let nv = self.notif_visible();
        (
            has_player.then_some((l, w, h)),
            (nv > 0.0).then_some((l, w, h)),
        )
    }

    fn show_notification(&self, n: crate::notify::Notif) {
        let px = (24.0 * self.scale()).round() as u32;
        *self.notif_icon.borrow_mut() = (!n.aumid.is_empty())
            .then(|| {
                self.icons.load_shell(
                    &format!("{}{}", crate::apps_index::APPS_FOLDER, n.aumid),
                    px,
                )
            })
            .flatten();
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) =
            format!("Notification from {}: {}. {}", n.app, n.title, n.body);
        *self.notif.borrow_mut() = Some(n);
        self.n_show.set(true);
        // SAFETY: restart the dismiss timer on our own window.
        unsafe { SetTimer(Some(self.hwnd), NOTIF_TIMER, NOTIF_MS, None) };
        self.notif_morph();
        // SAFETY: valid provider; live-region change so screen readers speak it.
        let _ = unsafe {
            windows::Win32::UI::Accessibility::UiaRaiseAutomationEvent(
                &self.provider,
                windows::Win32::UI::Accessibility::UIA_LiveRegionChangedEventId,
            )
        };
    }

    /// Show a quick status card, unless a notification is showing.
    fn show_hud(&self, hud: Hud) {
        if self.notif.borrow().is_some() && self.n_show.get() {
            return;
        }
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = hud.label.clone();
        let was_up = self.hud.borrow().is_some() && self.n_show.get();
        *self.hud.borrow_mut() = Some(hud);
        *self.notif.borrow_mut() = None;
        self.n_show.set(true);
        // SAFETY: restart the dismiss timer on our own window.
        unsafe { SetTimer(Some(self.hwnd), NOTIF_TIMER, HUD_MS, None) };
        if was_up {
            // Already open: just update the level.
            self.apply();
        } else {
            self.notif_morph();
        }
    }

    fn set_live(&self, text: Option<String>) {
        if *self.live.borrow() == text {
            return;
        }
        *self.live.borrow_mut() = text;
        self.refresh_visibility();
        self.apply();
    }

    fn set_focus(&self, on: bool) {
        if self.focus.replace(on) == on {
            return;
        }
        self.refresh_visibility();
        self.apply();
    }

    fn set_privacy(&self, mic: bool, cam: bool) {
        if self.privacy.replace((mic, cam)) == (mic, cam) {
            return;
        }
        self.refresh_visibility();
        self.apply();
    }

    fn dismiss_notification(&self) {
        // SAFETY: our own window's timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), NOTIF_TIMER) };
        if self.n_show.replace(false) {
            self.notif_morph();
        }
    }

    /// Clip the window to the current pill and redraw.
    fn apply(&self) {
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        // SAFETY: the region is handed to the window, which then owns it. A
        // plain rectangle around the notch and its ears: the outline itself
        // is drawn anti-aliased, and pixels outside it are transparent.
        unsafe {
            let region = match self.notch_now() {
                Some((l, w, h, _)) => {
                    CreateRectRgn(px(l - EAR), 0, px(l + w + EAR) + 1, px(TOP_GAP + h) + 1)
                }
                None => CreateRectRgn(0, 0, 0, 0),
            };
            SetWindowRgn(self.hwnd, Some(region), true);
        }
        let _ = self.draw();
    }

    fn set_media(&self, now: Option<NowPlaying>) {
        let art_changed =
            self.now.borrow().as_ref().map(|n| &n.art) != now.as_ref().map(|n| &n.art);
        if art_changed {
            let art = now
                .as_ref()
                .and_then(|n| n.art.as_deref())
                .and_then(|b| self.icons.decode(b));
            // SAFETY: valid WIC bitmap; out-pointers are locals.
            let aspect = art.as_ref().and_then(|a| unsafe {
                let (mut w, mut h) = (0u32, 0u32);
                a.GetSize(&mut w, &mut h).ok()?;
                (h > 0).then(|| w as f32 / h as f32)
            });
            self.art_aspect.set(aspect.unwrap_or(1.0));
            *self.art.borrow_mut() = art;
        }
        let source_changed =
            self.now.borrow().as_ref().map(|n| &n.source) != now.as_ref().map(|n| &n.source);
        if source_changed {
            // The playing app's icon, through the Apps folder like the launcher.
            let px = (20.0 * self.scale()).round() as u32;
            *self.badge.borrow_mut() =
                now.as_ref().filter(|n| !n.source.is_empty()).and_then(|n| {
                    self.icons.load_shell(
                        &format!("{}{}", crate::apps_index::APPS_FOLDER, n.source),
                        px,
                    )
                });
        }
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = match &now {
            Some(n) => format!(
                "Now playing: {}{}, {}",
                n.title,
                if n.artist.is_empty() {
                    String::new()
                } else {
                    format!(" by {}", n.artist)
                },
                if n.playing { "playing" } else { "paused" }
            ),
            None => "Nothing playing".into(),
        };
        let track_changed = match (self.now.borrow().as_ref(), now.as_ref()) {
            (Some(a), Some(b)) => a.title != b.title || a.artist != b.artist,
            _ => false,
        };
        *self.now.borrow_mut() = now;
        if track_changed && !self.reduced_motion {
            let was = self.running();
            self.pulse_started.set(Some(Instant::now()));
            self.ensure_timer(was);
        }
        self.update_progress_timer();
        self.refresh_visibility();
        self.apply();
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let t = self.t.get();
        let (left, w, h, radius) = self.notch_now().unwrap_or((0.0, 0.0, 0.0, 0.0));
        let (player_rect, notif_rect) = self.rects();
        let has_player = player_rect.is_some();
        // Player contents fade out while the notch shows a notification.
        let pa = 1.0 - ((self.notif_visible() - 0.0) * 2.0).clamp(0.0, 1.0);
        let top = TOP_GAP;
        let now = self.now.borrow().clone().unwrap_or_default();
        let white = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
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
            let rr = |l: f32, tp: f32, r: f32, b: f32, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: l,
                    top: tp,
                    right: r,
                    bottom: b,
                },
                radiusX: rad,
                radiusY: rad,
            };
            // The pill: pure black, like a camera notch, in both themes.
            let black = D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            };
            // The notch: flat along the screen edge with flared ears,
            // rounded bottom corners, anti-aliased.
            let notch_geom = notch_geometry(&dc.GetFactory()?, left, top, w, h, radius)?;
            if w > 0.0 {
                dc.FillGeometry(&notch_geom, &dc.CreateSolidColorBrush(&black, None)?, None);
                if self.glass.get() {
                    self.draw_rim(&dc, &notch_geom, (offset.x as f32, s), left, w)?;
                }
            }
            let brush = |a: f32| -> Result<ID2D1SolidColorBrush> {
                dc.CreateSolidColorBrush(&D2D1_COLOR_F { a, ..white }, None)
            };
            let art = self.art.borrow().clone();
            let draw_art = |rect: D2D_RECT_F, rad: f32, alpha: f32| -> Result<()> {
                if let Some(bmp) = art
                    .as_ref()
                    .and_then(|a| dc.CreateBitmapFromWicBitmap(a, None).ok())
                {
                    // Rounded art: clip through a rounded-rectangle layer.
                    let geom = dc.GetFactory()?.CreateRoundedRectangleGeometry(&rr(
                        rect.left,
                        rect.top,
                        rect.right,
                        rect.bottom,
                        rad,
                    ))?;
                    let params = windows::Win32::Graphics::Direct2D::D2D1_LAYER_PARAMETERS1 {
                        contentBounds: rect,
                        geometricMask: std::mem::ManuallyDrop::new(Some(geom.into())),
                        maskAntialiasMode:
                            windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: Matrix3x2::identity(),
                        opacity: alpha,
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: Default::default(),
                    };
                    dc.PushLayer(&params, None);
                    // Keep the image's proportions: crop the overflow ("cover").
                    let px = bmp.GetPixelSize();
                    let src = cover_source(
                        (px.width as f32, px.height as f32),
                        (rect.right - rect.left, rect.bottom - rect.top),
                    );
                    let src = D2D_RECT_F {
                        left: src.0,
                        top: src.1,
                        right: src.2,
                        bottom: src.3,
                    };
                    dc.DrawBitmap(&bmp, Some(&rect), 1.0, windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&src), None);
                    dc.PopLayer();
                    // Release the geometry reference held by the parameters.
                    drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
                } else {
                    dc.FillRoundedRectangle(
                        &rr(rect.left, rect.top, rect.right, rect.bottom, rad),
                        &brush(0.18 * alpha)?,
                    );
                }
                Ok(())
            };

            // Compact contents.
            let a = content_alpha(t, false) * pa;
            if has_player && a > 0.0 {
                let cy = top + h / 2.0;
                draw_art(
                    D2D_RECT_F {
                        left: left + 5.0,
                        top: cy - 9.0,
                        right: left + 23.0,
                        bottom: cy + 9.0,
                    },
                    5.0,
                    a,
                )?;
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: left + 30.0,
                        top,
                        right: left + w - 30.0,
                        bottom: top + h,
                    },
                    Default::default(),
                );
                let (tl, _, th) = g.layout(&now.title, &g.regular)?;
                dc.DrawTextLayout(
                    Vector2 {
                        X: left + 30.0,
                        Y: cy - th / 2.0,
                    },
                    &tl,
                    &brush(a)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                dc.PopAxisAlignedClip();
                // Playing: three still level bars; paused: a pause glyph.
                // A privacy dot takes that spot while the mic or camera is on.
                let (mic, cam) = self.privacy.get();
                if mic || cam {
                    // Drawn below with the other dots.
                } else if now.playing {
                    let bars = [6.0f32, 11.0, 8.0];
                    for (i, bh) in bars.iter().enumerate() {
                        let x = left + w - 22.0 + i as f32 * 4.5;
                        dc.FillRoundedRectangle(
                            &rr(x, cy + 5.5 - bh, x + 2.5, cy + 5.5, 1.2),
                            &brush(0.85 * a)?,
                        );
                    }
                } else {
                    let (pl, pw, ph) = g.layout(&GLYPH_PAUSE.to_string(), &g.icons)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: left + w - 12.0 - pw,
                            Y: cy - ph / 2.0,
                        },
                        &pl,
                        &brush(0.7 * a)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }

            // Expanded contents.
            let a = content_alpha(t, true) * pa;
            if has_player && a > 0.0 {
                // Album glow: the artwork, heavily blurred and dimmed, filling
                // the card behind everything else.
                if let Some(bmp) = art
                    .as_ref()
                    .and_then(|a| dc.CreateBitmapFromWicBitmap(a, None).ok())
                {
                    let blur = dc.CreateEffect(&CLSID_D2D1GaussianBlur)?;
                    blur.SetInput(0, &bmp, true);
                    blur.SetValue(
                        D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
                        D2D1_PROPERTY_TYPE_FLOAT,
                        &28.0f32.to_le_bytes(),
                    )?;
                    let card = notch_geom.clone();
                    let params = windows::Win32::Graphics::Direct2D::D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F {
                            left,
                            top,
                            right: left + w,
                            bottom: top + h,
                        },
                        geometricMask: std::mem::ManuallyDrop::new(Some(card.into())),
                        maskAntialiasMode:
                            windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: Matrix3x2::identity(),
                        opacity: 0.6 * a,
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: Default::default(),
                    };
                    dc.PushLayer(&params, None);
                    // Scale the image to cover the card, centred.
                    let px = bmp.GetPixelSize();
                    let k = (w / px.width.max(1) as f32).max(h / px.height.max(1) as f32)
                        * 1.2
                        * self.breath();
                    let (iw, ih) = (px.width as f32 * k, px.height as f32 * k);
                    let base = Matrix3x2::translation(offset.x as f32 / s, offset.y as f32 / s);
                    let place = Matrix3x2 {
                        M11: k,
                        M12: 0.0,
                        M21: 0.0,
                        M22: k,
                        M31: left + (w - iw) / 2.0,
                        M32: top + (h - ih) / 2.0,
                    };
                    dc.SetTransform(&(place * base));
                    dc.DrawImage(
                        &blur.GetOutput()?,
                        None,
                        None,
                        windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR,
                        windows::Win32::Graphics::Direct2D::Common::D2D1_COMPOSITE_MODE_SOURCE_OVER,
                    );
                    dc.SetTransform(&base);
                    dc.PopLayer();
                    drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
                    // Dim it so white text stays readable on any artwork.
                    dc.FillGeometry(
                        &notch_geom,
                        &dc.CreateSolidColorBrush(
                            &D2D1_COLOR_F {
                                r: 0.0,
                                g: 0.0,
                                b: 0.0,
                                a: 0.35 * a,
                            },
                            None,
                        )?,
                        None,
                    );
                }
                let art_w = art_frame_width(self.art_aspect.get());
                let art_rect = D2D_RECT_F {
                    left: left + 20.0,
                    top: top + 20.0,
                    right: left + 20.0 + art_w,
                    bottom: top + 20.0 + ART_H,
                };
                draw_art(art_rect, 12.0, a)?;
                // Source app badge on the artwork's corner.
                if let Some(badge) = self
                    .badge
                    .borrow()
                    .as_ref()
                    .and_then(|b| dc.CreateBitmapFromWicBitmap(b, None).ok())
                {
                    let (bx, by) = (art_rect.right - 12.0, art_rect.bottom - 12.0);
                    dc.FillEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: Vector2 { X: bx, Y: by },
                            radiusX: 13.0,
                            radiusY: 13.0,
                        },
                        &dc.CreateSolidColorBrush(&black, None)?,
                    );
                    dc.DrawBitmap(
                        &badge,
                        Some(&D2D_RECT_F { left: bx - 10.0, top: by - 10.0, right: bx + 10.0, bottom: by + 10.0 }),
                        a,
                        windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
                let tx = left + 20.0 + art_w + 16.0;
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: tx,
                        top,
                        right: left + w - 20.0,
                        bottom: top + h,
                    },
                    Default::default(),
                );
                let (tl, _, _) = g.layout(&now.title, &g.label)?;
                dc.DrawTextLayout(
                    Vector2 {
                        X: tx,
                        Y: top + 22.0,
                    },
                    &tl,
                    &brush(a)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                let (al, _, _) = g.layout(&now.artist, &g.regular)?;
                dc.DrawTextLayout(
                    Vector2 {
                        X: tx,
                        Y: top + 42.0,
                    },
                    &al,
                    &brush(0.7 * a)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                dc.PopAxisAlignedClip();
                // Progress: thin bar along the bottom of the text column.
                if now.duration_ms > 0 {
                    let frac = progress(now.position_now(), now.duration_ms);
                    let (bx0, bx1, by) = (tx, left + w - 20.0, top + h - 10.0);
                    dc.FillRoundedRectangle(&rr(bx0, by, bx1, by + 3.0, 1.5), &brush(0.2 * a)?);
                    dc.FillRoundedRectangle(
                        &rr(bx0, by, bx0 + (bx1 - bx0) * frac, by + 3.0, 1.5),
                        &brush(0.9 * a)?,
                    );
                }
                let glyphs = [
                    GLYPH_PREV,
                    if now.playing { GLYPH_PAUSE } else { GLYPH_PLAY },
                    GLYPH_NEXT,
                ];
                for (rect, glyph) in control_rects(art_w).iter().zip(glyphs) {
                    let (gl, gw, gh) = g.layout(&glyph.to_string(), &g.icons)?;
                    // Control rects are relative to the card's left edge.
                    let cx = left + (rect.0 + rect.2) / 2.0;
                    let cy = (rect.1 + rect.3) / 2.0;
                    // Draw the glyph 1.4x for comfortable targets.
                    let old = Matrix3x2::translation(offset.x as f32 / s, offset.y as f32 / s);
                    dc.SetTransform(
                        &(Matrix3x2::scale_around(1.4, 1.4, Vector2 { X: cx, Y: cy }) * old),
                    );
                    dc.DrawTextLayout(
                        Vector2 {
                            X: cx - gw / 2.0,
                            Y: cy - gh / 2.0,
                        },
                        &gl,
                        &brush(a)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    dc.SetTransform(&old);
                }
            }
            // A module's live activity, when nothing is playing.
            let live = self.live.borrow().clone();
            let la = (1.0 - self.notif_visible() * 2.0).clamp(0.0, 1.0);
            if let (false, Some(text), true) = (has_player, live, la > 0.0) {
                let (ll, lw, lh) = g.layout(&text, &g.regular)?;
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: left + 12.0,
                        top,
                        right: left + w - 12.0,
                        bottom: top + h,
                    },
                    Default::default(),
                );
                dc.DrawTextLayout(
                    Vector2 {
                        X: left + (w - lw) / 2.0,
                        Y: top + (h - lh) / 2.0,
                    },
                    &ll,
                    &brush(la)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                dc.PopAxisAlignedClip();
            }
            // Privacy dots at the right end: orange microphone, green camera.
            let (mic, cam) = self.privacy.get();
            let focus = self.focus.get();
            if (mic || cam || focus) && la > 0.0 && t < 0.5 {
                let mut x = left + w - 12.0;
                for (on, rgb) in [(cam, (0.25, 0.73, 0.31)), (mic, (0.96, 0.62, 0.04))] {
                    if on {
                        dc.FillEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: Vector2 {
                                    X: x,
                                    Y: top + h / 2.0,
                                },
                                radiusX: 3.5,
                                radiusY: 3.5,
                            },
                            &dc.CreateSolidColorBrush(
                                &D2D1_COLOR_F {
                                    r: rgb.0,
                                    g: rgb.1,
                                    b: rgb.2,
                                    a: la,
                                },
                                None,
                            )?,
                        );
                        x -= 11.0;
                    }
                }
                if focus {
                    let (ml, mw, mh) = g.layout("\u{E708}", &g.icons)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: x - mw / 2.0,
                            Y: top + (h - mh) / 2.0,
                        },
                        &ml,
                        &brush(0.85 * la)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }
            // Quick status card: glyph, label, level bar.
            if let (Some((nl, nw, nh)), Some(hud)) = (notif_rect, self.hud.borrow().clone()) {
                let ca = ((self.notif_visible() - 0.5) * 2.0).clamp(0.0, 1.0);
                if ca > 0.0 {
                    let tint = D2D1_COLOR_F {
                        r: ((hud.tint >> 16) & 0xFF) as f32 / 255.0,
                        g: ((hud.tint >> 8) & 0xFF) as f32 / 255.0,
                        b: (hud.tint & 0xFF) as f32 / 255.0,
                        a: ca,
                    };
                    let tb = dc.CreateSolidColorBrush(&tint, None)?;
                    let cy = top + nh / 2.0;
                    let (gl, gw, gh) = g.layout(&hud.glyph.to_string(), &g.icons)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: nl + 18.0,
                            Y: cy - gh / 2.0,
                        },
                        &gl,
                        &tb,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    let (tl, tw, th) = g.layout(&hud.label, &g.label)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: nl + nw - 18.0 - tw,
                            Y: cy - th / 2.0,
                        },
                        &tl,
                        &brush(ca)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    if let Some(level) = hud.level {
                        let (x0, x1) = (nl + 18.0 + gw + 12.0, nl + nw - 18.0 - tw - 14.0);
                        if x1 > x0 {
                            dc.FillRoundedRectangle(
                                &rr(x0, cy - 2.0, x1, cy + 2.0, 2.0),
                                &brush(0.22 * ca)?,
                            );
                            dc.FillRoundedRectangle(
                                &rr(
                                    x0,
                                    cy - 2.0,
                                    x0 + (x1 - x0) * level.clamp(0.0, 1.0),
                                    cy + 2.0,
                                    2.0,
                                ),
                                &tb,
                            );
                        }
                    }
                }
            }
            // Notification inside the same notch: app icon, "App · Title", body.
            if let (Some((nl, nw, nh)), Some(n)) = (notif_rect, self.notif.borrow().clone()) {
                // Contents fade in once the notch has mostly reshaped.
                let ca = ((self.notif_visible() - 0.5) * 2.0).clamp(0.0, 1.0);
                if ca > 0.0 {
                    dc.PushAxisAlignedClip(
                        &D2D_RECT_F {
                            left: nl,
                            top,
                            right: nl + nw,
                            bottom: top + nh,
                        },
                        Default::default(),
                    );
                    let icon_rect = D2D_RECT_F {
                        left: nl + 18.0,
                        top: top + (nh - 32.0) / 2.0,
                        right: nl + 50.0,
                        bottom: top + (nh + 32.0) / 2.0,
                    };
                    match self
                        .notif_icon
                        .borrow()
                        .as_ref()
                        .and_then(|i| dc.CreateBitmapFromWicBitmap(i, None).ok())
                    {
                        Some(bmp) => dc.DrawBitmap(
                            &bmp,
                            Some(&icon_rect),
                            ca,
                            windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                            None,
                            None,
                        ),
                        None => dc.FillRoundedRectangle(
                            &rr(icon_rect.left, icon_rect.top, icon_rect.right, icon_rect.bottom, 6.0),
                            &brush(0.2 * ca)?,
                        ),
                    }
                    let tx = nl + 62.0;
                    dc.PushAxisAlignedClip(
                        &D2D_RECT_F {
                            left: tx,
                            top,
                            right: nl + nw - 20.0,
                            bottom: top + nh,
                        },
                        Default::default(),
                    );
                    let head = if n.app.is_empty() {
                        n.title.clone()
                    } else {
                        format!("{} · {}", n.app, n.title)
                    };
                    let (hl, _, _) = g.layout(&head, &g.label)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: tx,
                            Y: top + nh / 2.0 - 19.0,
                        },
                        &hl,
                        &brush(ca)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    let (bl, _, _) = g.layout(&n.body, &g.regular)?;
                    dc.DrawTextLayout(
                        Vector2 {
                            X: tx,
                            Y: top + nh / 2.0 + 1.0,
                        },
                        &bl,
                        &brush(0.7 * ca)?,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    dc.PopAxisAlignedClip();
                    dc.PopAxisAlignedClip();
                }
            }
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }

    /// Which pill a point (DIPs) is over: `Some(true)` player,
    /// `Some(false)` notification.
    fn hit(&self, x: f32, y: f32) -> Option<bool> {
        let (player, notif) = self.rects();
        let inside =
            |r: Option<Span>| r.is_some_and(|(l, w, h)| x >= l && x < l + w && y < TOP_GAP + h);
        // One notch: while it shows a notification, clicks go to that.
        if self.notif_visible() > 0.5 && inside(notif) {
            Some(false)
        } else if inside(player) {
            Some(true)
        } else if inside(notif) {
            Some(false)
        } else {
            None
        }
    }

    fn click(&self, x: f32, y: f32) {
        if self.hit(x, y) == Some(false) {
            self.dismiss_notification();
            return;
        }
        // Control rects are relative to the card's left edge.
        let x = x - self.rects().0.map(|p| p.0).unwrap_or(0.0);
        if self.t.get() < 0.99 {
            return;
        }
        let cmds = [
            MediaCommand::Previous,
            MediaCommand::PlayPause,
            MediaCommand::Next,
        ];
        for (r, c) in control_rects(art_frame_width(self.art_aspect.get()))
            .iter()
            .zip(cmds)
        {
            if x >= r.0 && x < r.2 && y >= r.1 && y < r.3 {
                self.media.command(c);
            }
        }
    }
}

/// Register the island window class once per process.
pub fn register_class(hinst: HINSTANCE) -> Result<()> {
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        // SAFETY: loading a stock system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_HAND)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: fully initialised class with a static name.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(windows_core::Error::from_thread());
    }
    Ok(())
}

/// The island window. Dropping it destroys the window.
pub struct Island {
    hwnd: HWND,
    _target: IDCompositionTarget,
    data: *mut IslandData,
}

impl Island {
    /// Create the (hidden until something plays) island on `display`.
    pub fn new(
        gfx: Rc<Gfx>,
        icons: Rc<Icons>,
        media: Rc<Media>,
        display: &DisplayInfo,
        reduced_motion: bool,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let size = (
            (WINDOW_W * s).round() as i32,
            ((EXPANDED.1.max(NOTIF.1) + TOP_GAP) * s).round() as i32,
        );
        let x = display.bounds.left + (display.bounds.width() as i32 - size.0) / 2;
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("Now playing"),
                WS_POPUP,
                x,
                display.bounds.top,
                size.0,
                size.1,
                None,
                None,
                None,
                None,
            )?
        };
        // SAFETY: valid device/window; non-zero surface size.
        let (target, surface) = unsafe {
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
            (target, surface)
        };
        let name = Arc::new(Mutex::new(String::from("Nothing playing")));
        let data = Box::into_raw(Box::new(IslandData {
            gfx,
            icons,
            media,
            surface,
            hwnd,
            dpi: display.dpi,
            reduced_motion,
            now: RefCell::new(None),
            art: RefCell::new(None),
            art_aspect: Cell::new(1.0),
            badge: RefCell::new(None),
            t: Cell::new(0.0),
            from: Cell::new(0.0),
            started: Cell::new(None),
            hover: Cell::new(false),
            tracking: Cell::new(false),
            notif: RefCell::new(None),
            hud: RefCell::new(None),
            live: RefCell::new(None),
            privacy: Cell::new((false, false)),
            focus: Cell::new(false),
            glass: Cell::new(true),
            born: Instant::now(),
            notif_icon: RefCell::new(None),
            n_t: Cell::new(0.0),
            n_from: Cell::new(0.0),
            n_started: Cell::new(None),
            n_show: Cell::new(false),
            pulse_started: Cell::new(None),
            provider: BarProvider::create(hwnd, name.clone()),
            name,
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize) };
        Ok(Self {
            hwnd,
            _target: target,
            data,
        })
    }

    /// Update what's playing (hides the island when nothing is).
    pub fn set_media(&self, now: Option<NowPlaying>) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.set_media(now);
        }
    }

    /// Show a notification beside the player (or alone in the centre).
    pub fn show_notification(&self, n: crate::notify::Notif) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.show_notification(n);
        }
    }

    /// Show a quick status card (volume, charging, low battery).
    pub fn show_hud(&self, hud: Hud) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.show_hud(hud);
        }
    }

    /// A module's live activity text (shown when nothing is playing).
    pub fn set_live(&self, text: Option<String>) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.set_live(text);
        }
    }

    /// Liquid-glass rim light on the notch (config `island.glass`).
    pub fn set_glass(&self, on: bool) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            if d.glass.replace(on) != on {
                d.apply();
            }
        }
    }

    /// Focus on: a moon on the notch.
    pub fn set_focus(&self, on: bool) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.set_focus(on);
        }
    }

    /// Microphone / camera in use: orange and green dots on the notch.
    pub fn set_privacy(&self, mic: bool, cam: bool) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.set_privacy(mic, cam);
        }
    }

    /// Expand or collapse programmatically (tests and screenshots).
    pub fn set_expanded(&self, expanded: bool) {
        // SAFETY: `data` is valid while the island lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.hover.set(expanded);
            d.morph();
        }
    }

    /// Hide while a full-screen app is in front.
    pub fn set_visible(&self, visible: bool) {
        // SAFETY: `data` is valid while the island lives; our own window.
        let has_media = unsafe { self.data.as_ref() }
            .is_some_and(|d| d.now.borrow().is_some() || d.notif.borrow().is_some());
        // SAFETY: our own window.
        let _ = unsafe {
            ShowWindow(
                self.hwnd,
                if visible && has_media {
                    SW_SHOWNOACTIVATE
                } else {
                    SW_HIDE
                },
            )
        };
    }
}

impl Drop for Island {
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
    // SAFETY: USERDATA is 0 or a live IslandData owned by the Island.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const IslandData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_MOUSEMOVE => {
            if !d.tracking.replace(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid struct for our own window.
                let _ = unsafe { TrackMouseEvent(&mut tme) };
            }
            let s = d.scale();
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
            if d.hit(x, y) == Some(true) {
                // SAFETY: cancel a pending collapse on our own window.
                let _ = unsafe { KillTimer(Some(hwnd), COLLAPSE_TIMER) };
                if !d.hover.replace(true) {
                    d.morph();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            d.tracking.set(false);
            // SAFETY: one-shot timer on our own window.
            unsafe { SetTimer(Some(hwnd), COLLAPSE_TIMER, COLLAPSE_DELAY_MS, None) };
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // Quick actions (timers, Focus), anchored under the notch.
            let s = d.scale();
            let mut wr = windows::Win32::Foundation::RECT::default();
            // SAFETY: valid window and out-pointer.
            let _ =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut wr) };
            if let Some((l, w, h, _)) = d.notch_now() {
                let ax = (wr.left + ((l + w / 2.0) * s) as i32) as u16 as isize;
                let ay = (wr.top + (h * s) as i32) as u16 as isize;
                // SAFETY: the island lives on the UI thread; post to it.
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                        windows::Win32::System::Threading::GetCurrentThreadId(),
                        WM_APP_ISLAND_MENU,
                        WPARAM(0),
                        LPARAM(ax | (ay << 16)),
                    )
                };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let s = d.scale();
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
            d.click(x, y);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == COLLAPSE_TIMER => {
            // SAFETY: our own window's timer.
            let _ = unsafe { KillTimer(Some(hwnd), COLLAPSE_TIMER) };
            if d.hover.replace(false) {
                d.update_progress_timer();
                d.morph();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PROGRESS_TIMER => {
            let _ = d.draw();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == NOTIF_TIMER => {
            d.dismiss_notification();
            LRESULT(0)
        }
        crate::frames::WM_APP_FRAME => {
            crate::frames::ack(hwnd);
            if d.step() {
                crate::frames::release(hwnd);
            }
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
    fn easing_is_monotonic_and_bounded() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        let mut prev = 0.0;
        for i in 1..=20 {
            let v = ease_out_cubic(i as f32 / 20.0);
            assert!(v >= prev);
            prev = v;
        }
        assert!(ease_out_cubic(0.5) > 0.5, "ease-out front-loads motion");
    }

    #[test]
    fn pill_morphs_between_states() {
        assert_eq!(pill(0.0), (COLLAPSED.0, COLLAPSED.1, 10.0));
        assert_eq!(pill(1.0), (EXPANDED.0, EXPANDED.1, 24.0));
        let (w, h, _) = pill(0.5);
        assert!(w > COLLAPSED.0 && w < EXPANDED.0 && h > COLLAPSED.1 && h < EXPANDED.1);
        assert!(
            COLLAPSED.1 + TOP_GAP <= 30.0,
            "collapsed pill fits in the bar"
        );
    }

    #[test]
    fn contents_cross_fade_without_overlap() {
        assert_eq!(
            (content_alpha(0.0, false), content_alpha(0.0, true)),
            (1.0, 0.0)
        );
        assert_eq!(
            (content_alpha(1.0, false), content_alpha(1.0, true)),
            (0.0, 1.0)
        );
        // Never both visible: compact fades out before expanded fades in.
        for i in 0..=20 {
            let t = i as f32 / 20.0;
            assert!(content_alpha(t, false) == 0.0 || content_alpha(t, true) == 0.0);
        }
    }

    #[test]
    fn controls_fit_inside_the_card() {
        for aspect in [1.0, 16.0 / 9.0] {
            for r in control_rects(art_frame_width(aspect)) {
                assert!(r.0 >= 0.0 && r.2 <= EXPANDED.0 && r.3 <= EXPANDED.1 + TOP_GAP);
            }
        }
    }

    #[test]
    fn pulse_swells_then_settles() {
        assert_eq!(pulse(0.0), 0.0);
        assert!((pulse(0.5) - 1.0).abs() < 1e-6);
        assert_eq!(pulse(1.0), 0.0);
        assert_eq!(pulse(-0.1), 0.0);
    }

    #[test]
    fn progress_fraction_is_clamped() {
        assert_eq!(progress(0, 0), 0.0);
        assert_eq!(progress(30_000, 120_000), 0.25);
        assert_eq!(progress(999_999, 120_000), 1.0);
    }

    #[test]
    fn one_notch_morphs_into_the_notification() {
        let player = pill(0.0);
        assert_eq!(
            notch(Some(player), 0.0, NOTIF_CARD),
            player,
            "no notification: the player"
        );
        assert_eq!(
            notch(Some(player), 1.0, NOTIF_CARD),
            (NOTIF.0, NOTIF.1, NOTIF_R)
        );
        let (w, h, _) = notch(Some(player), 0.5, NOTIF_CARD);
        assert!(w > player.0 && w < NOTIF.0 && h > player.1 && h < NOTIF.1);
        // Nothing playing: grows out of a stub, ends as the same card.
        assert_eq!(notch(None, 1.0, NOTIF_CARD), (NOTIF.0, NOTIF.1, NOTIF_R));
        assert_eq!(notch(None, 1.0, HUD_CARD), HUD_CARD, "status card");
        // Centred, and the ears fit inside the window.
        for (w, _, _) in [
            notch(Some(pill(1.0)), 0.0, NOTIF_CARD),
            notch(None, 1.0, NOTIF_CARD),
        ] {
            let l = centred(w);
            assert!(l - EAR >= 0.0 && l + w + EAR <= WINDOW_W);
        }
    }

    #[test]
    fn volume_hud_shows_level_and_mute() {
        let h = volume_hud(0.42, false);
        assert_eq!(h.label, "42%");
        assert_eq!(h.level, Some(0.42));
        let m = volume_hud(0.42, true);
        assert_eq!((m.label.as_str(), m.level), ("Muted", Some(0.0)));
        assert_ne!(volume_hud(0.9, false).glyph, volume_hud(0.1, false).glyph);
    }

    #[test]
    fn battery_hud_only_on_meaningful_changes() {
        // Plugging in.
        let h = battery_hud(Some((40, false)), Some((40, true))).expect("charging");
        assert!(h.label.starts_with("Charging"));
        // Crossing 15% and 5% while discharging.
        assert!(battery_hud(Some((15, false)), Some((14, false))).is_some());
        assert!(battery_hud(Some((5, false)), Some((4, false))).is_some());
        // No card for ordinary drift, while charging, or without a battery.
        assert!(battery_hud(Some((50, false)), Some((49, false))).is_none());
        assert!(battery_hud(Some((15, true)), Some((14, true))).is_none());
        assert!(battery_hud(None, Some((40, true))).is_none());
        assert!(battery_hud(Some((40, true)), None).is_none());
    }

    #[test]
    fn art_frame_is_square_for_music_and_wide_for_video() {
        assert_eq!(art_frame_width(1.0), ART_H);
        assert_eq!(art_frame_width(16.0 / 9.0), ART_H * 16.0 / 9.0);
        assert_eq!(art_frame_width(3.0), ART_H * 16.0 / 9.0, "capped at 16:9");
        assert_eq!(art_frame_width(0.5), ART_H, "portrait shown square");
        assert_eq!(art_frame_width(f32::NAN), ART_H);
    }

    #[test]
    fn cover_crop_keeps_proportions() {
        // 16:9 thumbnail into a square: crop the sides equally.
        assert_eq!(
            cover_source((1280.0, 720.0), (72.0, 72.0)),
            (280.0, 0.0, 1000.0, 720.0)
        );
        // Square art into a wide frame: crop top and bottom.
        let (l, t, r, b) = cover_source((600.0, 600.0), (128.0, 72.0));
        assert_eq!((l, r), (0.0, 600.0));
        assert!(((b - t) / (r - l) - 72.0 / 128.0).abs() < 1e-4);
        // Matching aspect: no crop.
        assert_eq!(
            cover_source((1280.0, 720.0), (128.0, 72.0)),
            (0.0, 0.0, 1280.0, 720.0)
        );
    }
}
