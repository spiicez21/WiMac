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
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, SetWindowRgn};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_HAND,
    KillTimer, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEMOVE, WM_TIMER, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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
const ANIM_TIMER: usize = 1;
const COLLAPSE_TIMER: usize = 2;
const FRAME_MS: u32 = 16;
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
    // Fully round when collapsed, a soft 22 DIP card when expanded.
    (w, h, lerp(COLLAPSED.1 / 2.0, 22.0))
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

    /// Start morphing toward the hover state.
    fn morph(&self) {
        if self.reduced_motion {
            self.t.set(self.target());
            self.apply();
            return;
        }
        self.from.set(self.t.get());
        if self.started.replace(Some(Instant::now())).is_none() {
            // SAFETY: a frame timer on our own window; killed when settled.
            unsafe { SetTimer(Some(self.hwnd), ANIM_TIMER, FRAME_MS, None) };
        }
    }

    /// Advance the morph; returns true when finished.
    fn step(&self) -> bool {
        let Some(start) = self.started.get() else {
            return true;
        };
        let p = start.elapsed().as_secs_f32() * 1000.0 / MORPH_MS;
        let (from, to) = (self.from.get(), self.target());
        self.t.set(from + (to - from) * ease_out_cubic(p));
        self.apply();
        if p >= 1.0 {
            self.t.set(to);
            self.started.set(None);
            return true;
        }
        false
    }

    /// Clip the window to the current pill and redraw.
    fn apply(&self) {
        let s = self.scale();
        let (w, h, r) = pill(self.t.get());
        let left = ((EXPANDED.0 - w) / 2.0 * s).round() as i32;
        let top = (TOP_GAP * s).round() as i32;
        let (pw, ph, pr) = (
            (w * s).round() as i32,
            (h * s).round() as i32,
            (2.0 * r * s).round() as i32,
        );
        // SAFETY: the region is handed to the window, which then owns it.
        unsafe {
            // Extend above the window so the top corners are cut off flat
            // (attached to the screen edge) and only the bottom ones round.
            let rgn = CreateRoundRectRgn(left, top - pr, left + pw + 1, top + ph + 1, pr, pr);
            SetWindowRgn(self.hwnd, Some(rgn), true);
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
        let visible = now.is_some();
        *self.now.borrow_mut() = now;
        // SAFETY: our own window.
        let _ = unsafe { ShowWindow(self.hwnd, if visible { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        self.apply();
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let t = self.t.get();
        let (w, h, radius) = pill(t);
        let left = (EXPANDED.0 - w) / 2.0;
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
            // Rounded rect extended above the top edge: flat top, round bottom.
            dc.FillRoundedRectangle(
                &rr(left, top - radius, left + w, top + h, radius),
                &dc.CreateSolidColorBrush(&black, None)?,
            );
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
            let a = content_alpha(t, false);
            if a > 0.0 {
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
                if now.playing {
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
            let a = content_alpha(t, true);
            if a > 0.0 {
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
                    let card = dc.GetFactory()?.CreateRoundedRectangleGeometry(&rr(
                        left,
                        top - radius,
                        left + w,
                        top + h,
                        radius,
                    ))?;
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
                    let k = (w / px.width.max(1) as f32).max(h / px.height.max(1) as f32) * 1.2;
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
                    dc.FillRoundedRectangle(
                        &rr(left, top - radius, left + w, top + h, radius),
                        &dc.CreateSolidColorBrush(
                            &D2D1_COLOR_F {
                                r: 0.0,
                                g: 0.0,
                                b: 0.0,
                                a: 0.35 * a,
                            },
                            None,
                        )?,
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
                let glyphs = [
                    GLYPH_PREV,
                    if now.playing { GLYPH_PAUSE } else { GLYPH_PLAY },
                    GLYPH_NEXT,
                ];
                for (rect, glyph) in control_rects(art_w).iter().zip(glyphs) {
                    let (gl, gw, gh) = g.layout(&glyph.to_string(), &g.icons)?;
                    let cx = (rect.0 + rect.2) / 2.0;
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
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }

    fn click(&self, x: f32, y: f32) {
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
            (EXPANDED.0 * s).round() as i32,
            ((EXPANDED.1 + TOP_GAP) * s).round() as i32,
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
        let has_media = unsafe { self.data.as_ref() }.is_some_and(|d| d.now.borrow().is_some());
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
            // SAFETY: cancel a pending collapse on our own window.
            let _ = unsafe { KillTimer(Some(hwnd), COLLAPSE_TIMER) };
            if !d.hover.replace(true) {
                d.morph();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            d.tracking.set(false);
            // SAFETY: one-shot timer on our own window.
            unsafe { SetTimer(Some(hwnd), COLLAPSE_TIMER, COLLAPSE_DELAY_MS, None) };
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
                d.morph();
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == ANIM_TIMER => {
            if d.step() {
                // SAFETY: our own window's timer.
                let _ = unsafe { KillTimer(Some(hwnd), ANIM_TIMER) };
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
        assert_eq!(pill(0.0), (COLLAPSED.0, COLLAPSED.1, COLLAPSED.1 / 2.0));
        assert_eq!(pill(1.0), (EXPANDED.0, EXPANDED.1, 22.0));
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
