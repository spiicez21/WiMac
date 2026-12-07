//! The setup window: a borderless Windows 11 window with rounded corners and
//! an acrylic ("glass") system backdrop, drawn with Direct2D/DirectWrite.
//!
//! Install: splash → welcome → terms → privacy → options → installing → done.
//! Uninstall: splash → confirm → removing → done.
//!
//! Keyboard: Enter = primary button, Esc = back/close, Space = the page's
//! checkbox/first toggle, arrows/wheel scroll the terms.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1CreateFactory,
    ID2D1Brush, ID2D1Factory, ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_SPACE, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, HTCAPTION, HTCLIENT, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SetCursor, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE,
    WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
    WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_SYSMENU,
};
use windows_core::{BOOL, HSTRING, PCWSTR, w};
use windows_numerics::Vector2;

/// Worker finished (the result is in the shared slot).
const WM_APP_DONE: u32 = WM_APP + 1;
const ANIM_TIMER: usize = 1;
const W: f32 = 760.0;
const H: f32 = 520.0;
const TITLE_H: f32 = 48.0;
const PAD: f32 = 40.0;
const FOOTER_H: f32 = 72.0;
const SPLASH_MS: f32 = 1700.0;
const FADE_MS: f32 = 200.0;

/// Project links shown in the window (opened in the browser).
pub const REPO: &str = "https://github.com/spiicez21/WiMac";

const TERMS: &str = include_str!("../../../legal/TERMS.md");
const PRIVACY_URL: &str = "https://github.com/spiicez21/WiMac/blob/main/legal/PRIVACY.md";
const TERMS_URL: &str = "https://github.com/spiicez21/WiMac/blob/main/legal/TERMS.md";
const ISSUES_URL: &str = "https://github.com/spiicez21/WiMac/issues";

/// Pure: Markdown source → plain readable text for the terms box.
pub fn plain_text(md: &str) -> String {
    md.lines()
        .map(|l| {
            l.trim_start_matches('#')
                .trim_start()
                .replace("**", "")
                .replace('`', "")
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// What the window is for.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Install or update into `dir` from `source`.
    Install {
        /// Folder holding the package files.
        source: PathBuf,
        /// Install folder.
        dir: PathBuf,
        /// WiMac is already installed there.
        upgrade: bool,
    },
    /// Remove the install in `dir`.
    Uninstall {
        /// Install folder.
        dir: PathBuf,
    },
}

/// Choices made in the window, handed to the work function.
#[derive(Debug, Clone, Copy, Default)]
pub struct Choices {
    /// Start at sign-in (install).
    pub start_at_login: bool,
    /// Launch WiMac when setup closes (install).
    pub launch: bool,
    /// Delete settings and logs (uninstall).
    pub remove_data: bool,
}

/// The install/uninstall work, run on a worker thread.
pub type Work = Box<dyn FnOnce(Choices) -> Result<(), String> + Send>;

#[derive(Debug, Clone, PartialEq)]
enum Page {
    Splash,
    Welcome,
    Terms,
    Privacy,
    Options,
    Confirm,
    Working,
    Done,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    Close,
    Primary,
    Back,
    Accept,
    Login,
    Launch,
    RemoveData,
    Link(&'static str),
}

struct Theme {
    dark: bool,
    glass: bool,
}

struct State {
    hwnd: HWND,
    mode: Mode,
    page: Page,
    page_start: Instant,
    choices: Choices,
    accepted: bool,
    scroll: f32,
    scroll_max: f32,
    hover: Option<Action>,
    hits: Vec<(D2D_RECT_F, Action)>,
    work: Option<Work>,
    outcome: Arc<Mutex<Option<Result<(), String>>>>,
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: Option<ID2D1HwndRenderTarget>,
    theme: Theme,
    dpi: u32,
    animating: bool,
    /// Final result returned by [`run`].
    finished: Option<(bool, Choices)>,
}

fn col(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
}

fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

fn rr(r: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: r,
        radiusX: radius,
        radiusY: radius,
    }
}

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn system_dark() -> bool {
    let mut v = 1u32;
    let mut len = 4u32;
    // SAFETY: valid out-buffer of the stated size; read-only query.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        )
    }
    .is_ok();
    ok && v == 0
}

fn open_url(url: &str) {
    if url.starts_with("https://") {
        // SAFETY: static verb and an owned string that outlives the call.
        let _ = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
    }
}

impl State {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn is_install(&self) -> bool {
        matches!(self.mode, Mode::Install { .. })
    }

    fn go(&mut self, page: Page) {
        self.page = page;
        self.page_start = Instant::now();
        self.hover = None;
        self.start_anim();
    }

    fn start_anim(&mut self) {
        if !self.animating {
            self.animating = true;
            // SAFETY: timer on our own window, killed when animation settles.
            unsafe { SetTimer(Some(self.hwnd), ANIM_TIMER, 16, None) };
        }
    }

    fn redraw(&self) {
        // SAFETY: our own window.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    /// Page order for the step dots and Back.
    fn steps(&self) -> Vec<Page> {
        if self.is_install() {
            vec![Page::Welcome, Page::Terms, Page::Privacy, Page::Options]
        } else {
            vec![Page::Confirm]
        }
    }

    fn primary_enabled(&self) -> bool {
        !(self.page == Page::Terms && !self.accepted) && self.page != Page::Working
    }

    fn primary(&mut self) {
        if !self.primary_enabled() {
            return;
        }
        match self.page {
            Page::Splash => self.go(if self.is_install() {
                Page::Welcome
            } else {
                Page::Confirm
            }),
            Page::Welcome => self.go(Page::Terms),
            Page::Terms => self.go(Page::Privacy),
            Page::Privacy => self.go(Page::Options),
            Page::Options | Page::Confirm => self.start_work(),
            Page::Done => {
                self.finished = Some((true, self.choices));
                // SAFETY: our own window.
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
            Page::Failed(_) => self.close(),
            Page::Working => {}
        }
    }

    fn back(&mut self) {
        let steps = self.steps();
        match steps.iter().position(|p| *p == self.page) {
            Some(i) if i > 0 => self.go(steps[i - 1].clone()),
            _ => self.close(),
        }
    }

    fn close(&mut self) {
        if self.page == Page::Working {
            return; // can't stop midway
        }
        let ok = self.page == Page::Done;
        self.finished = Some((ok, self.choices));
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn start_work(&mut self) {
        let Some(work) = self.work.take() else { return };
        let choices = self.choices;
        let slot = self.outcome.clone();
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let r = work(choices);
            if let Ok(mut s) = slot.lock() {
                *s = Some(r);
            }
            // SAFETY: posting to a window handle; if it closed, this fails harmlessly.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_APP_DONE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        });
        self.go(Page::Working);
    }

    fn act(&mut self, a: Action) {
        match a {
            Action::Close => self.close(),
            Action::Primary => self.primary(),
            Action::Back => self.back(),
            Action::Accept => self.accepted = !self.accepted,
            Action::Login => self.choices.start_at_login = !self.choices.start_at_login,
            Action::Launch => self.choices.launch = !self.choices.launch,
            Action::RemoveData => self.choices.remove_data = !self.choices.remove_data,
            Action::Link(url) => open_url(url),
        }
        self.redraw();
    }

    fn hit(&self, x: f32, y: f32) -> Option<Action> {
        self.hits
            .iter()
            .rev()
            .find(|(r, _)| inside(r, x, y))
            .map(|(_, a)| *a)
    }

    fn ensure_target(&mut self) -> windows_core::Result<()> {
        let mut rc = RECT::default();
        // SAFETY: valid out-pointer.
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.hwnd, &mut rc)? };
        let size = D2D_SIZE_U {
            width: (rc.right - rc.left).max(1) as u32,
            height: (rc.bottom - rc.top).max(1) as u32,
        };
        if let Some(rt) = &self.rt {
            // SAFETY: plain resize of our own target.
            unsafe { rt.Resize(&size)? };
            return Ok(());
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: size,
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        // SAFETY: valid property structs for a live window.
        self.rt = Some(unsafe { self.factory.CreateHwndRenderTarget(&props, &hwnd_props)? });
        Ok(())
    }

    fn font(
        &self,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
    ) -> windows_core::Result<IDWriteTextFormat> {
        // SAFETY: static family name; the format is immutable once created.
        unsafe {
            self.dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            )
        }
    }

    fn paint(&mut self) -> windows_core::Result<()> {
        self.ensure_target()?;
        let Some(rt) = self.rt.clone() else {
            return Ok(());
        };
        let mut hits = Vec::new();
        let mut scroll = self.scroll;
        let mut scroll_max = self.scroll_max;
        let dark = self.theme.dark;
        let elapsed = self.page_start.elapsed().as_secs_f32() * 1000.0;
        // Page fade-in (splash has its own animation).
        let fade = if self.page == Page::Splash {
            1.0
        } else {
            ease(elapsed / FADE_MS)
        };
        let slide = (1.0 - fade) * 10.0;

        let text_c = if dark {
            col(255, 255, 255, 0.95)
        } else {
            col(20, 20, 24, 0.95)
        };
        let sub_c = if dark {
            col(255, 255, 255, 0.64)
        } else {
            col(20, 20, 24, 0.62)
        };
        let card_c = if dark {
            col(255, 255, 255, 0.06)
        } else {
            col(255, 255, 255, 0.55)
        };
        let edge_c = if dark {
            col(255, 255, 255, 0.10)
        } else {
            col(0, 0, 0, 0.08)
        };
        let accent = col(0x5B, 0x5B, 0xD6, 1.0);
        let warn_c = col(0xF5, 0xA5, 0x24, 1.0);
        let danger = col(0xE0, 0x4F, 0x4F, 1.0);
        let ok_c = col(0x2E, 0xB8, 0x6E, 1.0);

        // SAFETY: paired BeginDraw/EndDraw on our own target; resources are
        // created and used only between them.
        unsafe {
            rt.BeginDraw();
            rt.SetDpi(self.dpi as f32, self.dpi as f32);
            // Glass: a translucent tint over the acrylic backdrop. Without a
            // backdrop (transparency off, older Windows) an opaque surface.
            let base = match (self.theme.glass, dark) {
                (true, true) => col(22, 22, 28, 0.58),
                (true, false) => col(246, 246, 250, 0.62),
                (false, true) => col(30, 30, 36, 1.0),
                (false, false) => col(243, 243, 247, 1.0),
            };
            rt.Clear(Some(&col(0, 0, 0, 0.0)));
            let b = |c: D2D1_COLOR_F, a: f32| -> windows_core::Result<ID2D1Brush> {
                let mut c = c;
                c.a *= a;
                Ok(rt.CreateSolidColorBrush(&c, None)?.into())
            };
            rt.FillRectangle(&rect(0.0, 0.0, W, H), &b(base, 1.0)?);

            let text = |s: &str,
                        size: f32,
                        weight: DWRITE_FONT_WEIGHT,
                        x: f32,
                        y: f32,
                        width: f32,
                        c: D2D1_COLOR_F,
                        a: f32|
             -> windows_core::Result<f32> {
                let fmt = self.font(size, weight)?;
                let wide: Vec<u16> = s.encode_utf16().collect();
                let layout = self.dwrite.CreateTextLayout(&wide, &fmt, width, 10_000.0)?;
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                rt.DrawTextLayout(
                    Vector2 { X: x, Y: y },
                    &layout,
                    &b(c, a)?,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                Ok(m.height)
            };

            // Brand mark: gradient squircle with an island pill and dock dots.
            let logo = |cx: f32, cy: f32, size: f32, a: f32| -> windows_core::Result<()> {
                let stops = [
                    D2D1_GRADIENT_STOP {
                        position: 0.0,
                        color: col(0x6E, 0x5B, 0xFF, a),
                    },
                    D2D1_GRADIENT_STOP {
                        position: 1.0,
                        color: col(0xFF, 0x5B, 0xA8, a),
                    },
                ];
                let coll = rt.CreateGradientStopCollection(
                    &stops,
                    D2D1_GAMMA_2_2,
                    D2D1_EXTEND_MODE_CLAMP,
                )?;
                let half = size / 2.0;
                let grad = rt.CreateLinearGradientBrush(
                    &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: Vector2 {
                            X: cx - half,
                            Y: cy - half,
                        },
                        endPoint: Vector2 {
                            X: cx + half,
                            Y: cy + half,
                        },
                    },
                    None,
                    &coll,
                )?;
                rt.FillRoundedRectangle(
                    &rr(
                        rect(cx - half, cy - half, cx + half, cy + half),
                        size * 0.27,
                    ),
                    &grad,
                );
                let white = b(col(255, 255, 255, 1.0), a)?;
                let pw = size * 0.46;
                let ph = size * 0.14;
                let py = cy - size * 0.16;
                rt.FillRoundedRectangle(
                    &rr(
                        rect(cx - pw / 2.0, py - ph / 2.0, cx + pw / 2.0, py + ph / 2.0),
                        ph / 2.0,
                    ),
                    &white,
                );
                let dots = b(col(255, 255, 255, 0.85), a)?;
                for i in -1..=1 {
                    let dx = cx + i as f32 * size * 0.17;
                    let dy = cy + size * 0.2;
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: dx, Y: dy },
                            radiusX: size * 0.055,
                            radiusY: size * 0.055,
                        },
                        &dots,
                    );
                }
                Ok(())
            };

            if self.page == Page::Splash {
                // Logo scales in, then the name and version fade in.
                let t = ease(elapsed / 650.0);
                let size = 96.0 * (0.82 + 0.18 * t);
                logo(W / 2.0, H / 2.0 - 36.0, size, t)?;
                let ta = ease((elapsed - 450.0) / 500.0);
                let nm = "WiMac";
                text(
                    nm,
                    30.0,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    W / 2.0 - 46.0,
                    H / 2.0 + 30.0 + (1.0 - ta) * 8.0,
                    200.0,
                    text_c,
                    ta,
                )?;
                let ver = wimac_core::version::display();
                text(
                    &ver,
                    13.0,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    W / 2.0 - 40.0,
                    H / 2.0 + 74.0,
                    200.0,
                    sub_c,
                    ta,
                )?;
                let ba = ease((elapsed - 900.0) / 400.0);
                text(
                    "Public beta",
                    12.0,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    W / 2.0 - 33.0,
                    H - 44.0,
                    200.0,
                    sub_c,
                    ba * 0.8,
                )?;
            } else {
                // Title bar: mark, title, step dots, close.
                logo(PAD - 8.0, TITLE_H / 2.0 + 2.0, 22.0, 1.0)?;
                let title = if self.is_install() {
                    "WiMac Setup"
                } else {
                    "Uninstall WiMac"
                };
                text(
                    title,
                    13.0,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    PAD + 12.0,
                    16.0,
                    300.0,
                    text_c,
                    1.0,
                )?;
                let steps = self.steps();
                if let Some(cur) = steps.iter().position(|p| *p == self.page) {
                    let n = steps.len() as f32;
                    let x0 = W / 2.0 - (n * 18.0) / 2.0;
                    for i in 0..steps.len() {
                        let active = i == cur;
                        let wdt = if active { 20.0 } else { 6.0 };
                        let x = x0 + i as f32 * 18.0;
                        let c = if active {
                            accent
                        } else if i < cur {
                            sub_c
                        } else {
                            edge_c
                        };
                        rt.FillRoundedRectangle(
                            &rr(rect(x, 22.0, x + wdt, 28.0), 3.0),
                            &b(c, 1.0)?,
                        );
                    }
                }
                let close_r = rect(W - 52.0, 0.0, W, TITLE_H - 6.0);
                if self.page != Page::Working {
                    if self.hover == Some(Action::Close) {
                        rt.FillRoundedRectangle(
                            &rr(rect(W - 48.0, 8.0, W - 12.0, 36.0), 6.0),
                            &b(danger, 0.9)?,
                        );
                    }
                    let x_c = b(text_c, 0.85)?;
                    let (cx, cy) = (W - 30.0, 22.0);
                    rt.DrawLine(
                        Vector2 {
                            X: cx - 5.0,
                            Y: cy - 5.0,
                        },
                        Vector2 {
                            X: cx + 5.0,
                            Y: cy + 5.0,
                        },
                        &x_c,
                        1.2,
                        None,
                    );
                    rt.DrawLine(
                        Vector2 {
                            X: cx + 5.0,
                            Y: cy - 5.0,
                        },
                        Vector2 {
                            X: cx - 5.0,
                            Y: cy + 5.0,
                        },
                        &x_c,
                        1.2,
                        None,
                    );
                    hits.push((close_r, Action::Close));
                }

                let y0 = TITLE_H + 20.0 + slide;
                let cw = W - 2.0 * PAD;
                let a = fade;
                let card = |r: D2D_RECT_F,
                            fill: D2D1_COLOR_F,
                            edge: D2D1_COLOR_F|
                 -> windows_core::Result<()> {
                    rt.FillRoundedRectangle(&rr(r, 12.0), &b(fill, a)?);
                    rt.DrawRoundedRectangle(&rr(r, 12.0), &b(edge, a)?, 1.0, None);
                    Ok(())
                };
                // Toggle switch at the right of a row; returns its hit rect.
                let toggle = |x: f32, y: f32, on: bool| -> windows_core::Result<()> {
                    let r = rect(x, y, x + 40.0, y + 20.0);
                    if on {
                        rt.FillRoundedRectangle(&rr(r, 10.0), &b(accent, a)?);
                    } else {
                        rt.DrawRoundedRectangle(&rr(r, 10.0), &b(sub_c, a)?, 1.0, None);
                    }
                    let kx = if on { x + 30.0 } else { x + 10.0 };
                    let kc = if on { col(255, 255, 255, 1.0) } else { sub_c };
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: Vector2 { X: kx, Y: y + 10.0 },
                            radiusX: 6.0,
                            radiusY: 6.0,
                        },
                        &b(kc, a)?,
                    );
                    Ok(())
                };
                let checkbox = |x: f32, y: f32, on: bool| -> windows_core::Result<()> {
                    let r = rect(x, y, x + 20.0, y + 20.0);
                    if on {
                        rt.FillRoundedRectangle(&rr(r, 5.0), &b(accent, a)?);
                        let wc = b(col(255, 255, 255, 1.0), a)?;
                        rt.DrawLine(
                            Vector2 {
                                X: x + 5.0,
                                Y: y + 10.5,
                            },
                            Vector2 {
                                X: x + 8.5,
                                Y: y + 14.0,
                            },
                            &wc,
                            1.8,
                            None,
                        );
                        rt.DrawLine(
                            Vector2 {
                                X: x + 8.5,
                                Y: y + 14.0,
                            },
                            Vector2 {
                                X: x + 15.0,
                                Y: y + 6.5,
                            },
                            &wc,
                            1.8,
                            None,
                        );
                    } else {
                        rt.DrawRoundedRectangle(&rr(r, 5.0), &b(sub_c, a)?, 1.2, None);
                    }
                    Ok(())
                };

                let mut primary_label = "Next";
                let mut back_label = Some("Back");
                let mut primary_color = accent;

                match self.page.clone() {
                    Page::Welcome => {
                        let upgrade = matches!(self.mode, Mode::Install { upgrade: true, .. });
                        let h = text(
                            if upgrade {
                                "Update WiMac"
                            } else {
                                "Welcome to WiMac"
                            },
                            26.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            y0,
                            cw,
                            text_c,
                            a,
                        )?;
                        let h2 = text(
                            "A macOS-inspired layer on top of Windows 11: a menu bar, dock, launcher, media island and window tools. Explorer and the Windows taskbar stay exactly as they are.",
                            14.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            y0 + h + 6.0,
                            cw,
                            sub_c,
                            a,
                        )?;
                        let mut y = y0 + h + h2 + 22.0;
                        let feats = [
                            (
                                "Menu bar & Control Center",
                                "Wi-Fi, Bluetooth, sound and media, one click away.",
                            ),
                            (
                                "Dock & launcher",
                                "Pinned apps, running apps, and search with Win+Alt+Space.",
                            ),
                            (
                                "Media island & window tools",
                                "Now playing, notifications, snapping with Win+Alt+arrows.",
                            ),
                        ];
                        let fw = (cw - 24.0) / 3.0;
                        for (i, (t, d)) in feats.iter().enumerate() {
                            let x = PAD + i as f32 * (fw + 12.0);
                            card(rect(x, y, x + fw, y + 104.0), card_c, edge_c)?;
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 {
                                        X: x + 22.0,
                                        Y: y + 24.0,
                                    },
                                    radiusX: 5.0,
                                    radiusY: 5.0,
                                },
                                &b(accent, a)?,
                            );
                            text(
                                t,
                                13.5,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                x + 16.0,
                                y + 38.0,
                                fw - 32.0,
                                text_c,
                                a,
                            )?;
                            text(
                                d,
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                x + 16.0,
                                y + 58.0,
                                fw - 32.0,
                                sub_c,
                                a,
                            )?;
                        }
                        y += 120.0;
                        // Beta warning.
                        card(
                            rect(PAD, y, W - PAD, y + 76.0),
                            col(0xF5, 0xA5, 0x24, if dark { 0.12 } else { 0.16 }),
                            col(0xF5, 0xA5, 0x24, 0.45),
                        )?;
                        text(
                            "!",
                            16.0,
                            DWRITE_FONT_WEIGHT_BOLD,
                            PAD + 18.0,
                            y + 12.0,
                            20.0,
                            warn_c,
                            a,
                        )?;
                        text(
                            "This is a public beta",
                            13.5,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD + 40.0,
                            y + 12.0,
                            cw - 60.0,
                            text_c,
                            a,
                        )?;
                        text(
                            "Expect bugs. WiMac never replaces your desktop: quit it any time from Task Manager, start it in safe mode with wimac --safe-mode, and uninstall from Settings > Apps.",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 40.0,
                            y + 32.0,
                            cw - 60.0,
                            sub_c,
                            a,
                        )?;
                        back_label = None;
                    }
                    Page::Terms => {
                        let h = text(
                            "Terms of use",
                            22.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            y0,
                            cw,
                            text_c,
                            a,
                        )?;
                        let box_top = y0 + h + 12.0;
                        let box_bottom = H - FOOTER_H - 52.0;
                        let r = rect(PAD, box_top, W - PAD, box_bottom);
                        card(r, card_c, edge_c)?;
                        let body = plain_text(TERMS);
                        let fmt = self.font(12.5, DWRITE_FONT_WEIGHT_NORMAL)?;
                        let wide: Vec<u16> = body.encode_utf16().collect();
                        let inner_w = cw - 44.0;
                        let layout = self
                            .dwrite
                            .CreateTextLayout(&wide, &fmt, inner_w, 10_000.0)?;
                        let mut m = DWRITE_TEXT_METRICS::default();
                        layout.GetMetrics(&mut m)?;
                        let view = box_bottom - box_top - 28.0;
                        scroll_max = (m.height - view).max(0.0);
                        scroll = scroll.clamp(0.0, scroll_max);
                        rt.PushAxisAlignedClip(
                            &rect(r.left + 1.0, r.top + 14.0, r.right - 1.0, r.bottom - 14.0),
                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        );
                        rt.DrawTextLayout(
                            Vector2 {
                                X: PAD + 18.0,
                                Y: box_top + 14.0 - scroll,
                            },
                            &layout,
                            &b(sub_c, a)?,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                        rt.PopAxisAlignedClip();
                        if scroll_max > 0.0 {
                            let track = box_bottom - box_top - 24.0;
                            let thumb = (view / m.height * track).max(24.0);
                            let ty = box_top + 12.0 + (track - thumb) * (scroll / scroll_max);
                            rt.FillRoundedRectangle(
                                &rr(rect(W - PAD - 9.0, ty, W - PAD - 5.0, ty + thumb), 2.0),
                                &b(sub_c, a * 0.6)?,
                            );
                        }
                        let cy = box_bottom + 16.0;
                        checkbox(PAD, cy, self.accepted)?;
                        text(
                            "I have read and accept the terms of use",
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 30.0,
                            cy + 1.0,
                            400.0,
                            text_c,
                            a,
                        )?;
                        hits.push((
                            rect(PAD - 4.0, cy - 4.0, PAD + 330.0, cy + 24.0),
                            Action::Accept,
                        ));
                        let lx = W - PAD - 150.0;
                        text(
                            "Open full terms",
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            lx + 40.0,
                            cy + 2.0,
                            150.0,
                            accent,
                            a,
                        )?;
                        hits.push((
                            rect(lx + 36.0, cy - 2.0, W - PAD, cy + 22.0),
                            Action::Link(TERMS_URL),
                        ));
                    }
                    Page::Privacy => {
                        let h = text(
                            "Your privacy",
                            22.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            y0,
                            cw,
                            text_c,
                            a,
                        )?;
                        let h2 = text(
                            "WiMac collects nothing and sends nothing. Everything stays on this PC.",
                            14.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            y0 + h + 4.0,
                            cw,
                            sub_c,
                            a,
                        )?;
                        let mut y = y0 + h + h2 + 18.0;
                        let rows = [
                            (
                                "No telemetry or accounts",
                                "No analytics, crash uploads, tracking or sign-in. WiMac makes no network connections of its own.",
                            ),
                            (
                                "Reads only what it shows",
                                "Now playing, new notifications (if you allow it in Windows), open windows and system status, kept in memory.",
                            ),
                            (
                                "Local settings and logs",
                                "Stored in %LOCALAPPDATA%\\WiMac. Logs never contain notification text or window titles.",
                            ),
                            (
                                "Diagnostics only on request",
                                "Settings > About > Export writes a folder to your Desktop. Nothing is uploaded.",
                            ),
                        ];
                        card(
                            rect(PAD, y, W - PAD, y + rows.len() as f32 * 58.0 + 8.0),
                            card_c,
                            edge_c,
                        )?;
                        y += 12.0;
                        for (t, d) in rows {
                            rt.FillEllipse(
                                &D2D1_ELLIPSE {
                                    point: Vector2 {
                                        X: PAD + 22.0,
                                        Y: y + 9.0,
                                    },
                                    radiusX: 4.0,
                                    radiusY: 4.0,
                                },
                                &b(ok_c, a)?,
                            );
                            text(
                                t,
                                13.0,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                PAD + 38.0,
                                y,
                                cw - 60.0,
                                text_c,
                                a,
                            )?;
                            text(
                                d,
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                PAD + 38.0,
                                y + 19.0,
                                cw - 60.0,
                                sub_c,
                                a,
                            )?;
                            y += 58.0;
                        }
                        let ly = y + 14.0;
                        text(
                            "Read the full privacy policy",
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            ly,
                            300.0,
                            accent,
                            a,
                        )?;
                        hits.push((
                            rect(PAD - 4.0, ly - 4.0, PAD + 190.0, ly + 20.0),
                            Action::Link(PRIVACY_URL),
                        ));
                    }
                    Page::Options => {
                        let (dir, upgrade) = match &self.mode {
                            Mode::Install { dir, upgrade, .. } => {
                                (dir.display().to_string(), *upgrade)
                            }
                            Mode::Uninstall { dir } => (dir.display().to_string(), false),
                        };
                        let h = text(
                            "Options",
                            22.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            y0,
                            cw,
                            text_c,
                            a,
                        )?;
                        let mut y = y0 + h + 14.0;
                        let rows: [(&str, &str, bool, Action); 2] = [
                            (
                                "Start WiMac when I sign in",
                                "Adds WiMac to your startup apps. Change it later in Task Manager > Startup apps.",
                                self.choices.start_at_login,
                                Action::Login,
                            ),
                            (
                                "Open WiMac when setup finishes",
                                "Starts the menu bar, dock and island right away.",
                                self.choices.launch,
                                Action::Launch,
                            ),
                        ];
                        for (t, d, on, act) in rows {
                            let r = rect(PAD, y, W - PAD, y + 66.0);
                            let hl = if self.hover == Some(act) {
                                if dark {
                                    col(255, 255, 255, 0.09)
                                } else {
                                    col(255, 255, 255, 0.75)
                                }
                            } else {
                                card_c
                            };
                            card(r, hl, edge_c)?;
                            text(
                                t,
                                13.5,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                PAD + 18.0,
                                y + 13.0,
                                cw - 110.0,
                                text_c,
                                a,
                            )?;
                            text(
                                d,
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                PAD + 18.0,
                                y + 33.0,
                                cw - 110.0,
                                sub_c,
                                a,
                            )?;
                            toggle(W - PAD - 58.0, y + 23.0, on)?;
                            hits.push((r, act));
                            y += 76.0;
                        }
                        card(rect(PAD, y, W - PAD, y + 58.0), card_c, edge_c)?;
                        text(
                            "Install location (your account only, no administrator rights)",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 18.0,
                            y + 10.0,
                            cw - 36.0,
                            sub_c,
                            a,
                        )?;
                        text(
                            &dir,
                            12.5,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD + 18.0,
                            y + 30.0,
                            cw - 36.0,
                            text_c,
                            a,
                        )?;
                        y += 70.0;
                        if upgrade {
                            text(
                                "WiMac will close while it updates. Your settings are kept.",
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                PAD,
                                y,
                                cw,
                                warn_c,
                                a,
                            )?;
                        }
                        primary_label = if upgrade { "Update" } else { "Install" };
                    }
                    Page::Confirm => {
                        let dir = match &self.mode {
                            Mode::Uninstall { dir } | Mode::Install { dir, .. } => {
                                dir.display().to_string()
                            }
                        };
                        let h = text(
                            "Uninstall WiMac?",
                            24.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            y0,
                            cw,
                            text_c,
                            a,
                        )?;
                        let h2 = text(
                            "WiMac will close, and the following will be removed from this account:",
                            14.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            y0 + h + 4.0,
                            cw,
                            sub_c,
                            a,
                        )?;
                        let mut y = y0 + h + h2 + 16.0;
                        card(rect(PAD, y, W - PAD, y + 116.0), card_c, edge_c)?;
                        for (i, line) in [
                            format!("Program files in {dir}"),
                            "The Start-menu shortcut and the Installed apps entry".to_string(),
                            "Start at sign-in, if it was turned on".to_string(),
                            "Explorer and the Windows taskbar are not affected".to_string(),
                        ]
                        .iter()
                        .enumerate()
                        {
                            let c = if i == 3 { ok_c } else { sub_c };
                            text(
                                &format!("•  {line}"),
                                12.5,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                PAD + 18.0,
                                y + 12.0 + i as f32 * 24.0,
                                cw - 36.0,
                                c,
                                a,
                            )?;
                        }
                        y += 128.0;
                        let r = rect(PAD, y, W - PAD, y + 66.0);
                        card(r, card_c, edge_c)?;
                        text(
                            "Also delete my settings and logs",
                            13.5,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD + 18.0,
                            y + 13.0,
                            cw - 110.0,
                            text_c,
                            a,
                        )?;
                        text(
                            "Off: they stay in %LOCALAPPDATA%\\WiMac, so reinstalling restores them.",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 18.0,
                            y + 33.0,
                            cw - 110.0,
                            sub_c,
                            a,
                        )?;
                        toggle(W - PAD - 58.0, y + 23.0, self.choices.remove_data)?;
                        hits.push((r, Action::RemoveData));
                        if self.choices.remove_data {
                            text(
                                "Your WiMac settings will be permanently deleted. This can't be undone.",
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                PAD,
                                y + 76.0,
                                cw,
                                danger,
                                a,
                            )?;
                        }
                        primary_label = "Uninstall";
                        primary_color = danger;
                        back_label = Some("Cancel");
                    }
                    Page::Working => {
                        let title = if self.is_install() {
                            "Installing WiMac…"
                        } else {
                            "Removing WiMac…"
                        };
                        text(
                            title,
                            22.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD,
                            H / 2.0 - 60.0,
                            cw,
                            text_c,
                            a,
                        )?;
                        text(
                            "This takes a few seconds. Please don't close this window.",
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            H / 2.0 - 26.0,
                            cw,
                            sub_c,
                            a,
                        )?;
                        let track = rect(PAD, H / 2.0 + 12.0, W - PAD, H / 2.0 + 18.0);
                        rt.FillRoundedRectangle(&rr(track, 3.0), &b(edge_c, 1.0)?);
                        // Indeterminate sweep.
                        let t = (elapsed / 1300.0).fract();
                        let seg = cw * 0.3;
                        let x = PAD - seg + (cw + seg) * ease(t);
                        rt.PushAxisAlignedClip(&track, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        rt.FillRoundedRectangle(
                            &rr(rect(x, track.top, x + seg, track.bottom), 3.0),
                            &b(accent, 1.0)?,
                        );
                        rt.PopAxisAlignedClip();
                        back_label = None;
                    }
                    Page::Done => {
                        let cy = y0 + 46.0;
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 {
                                    X: PAD + 26.0,
                                    Y: cy,
                                },
                                radiusX: 26.0,
                                radiusY: 26.0,
                            },
                            &b(ok_c, a)?,
                        );
                        let wc = b(col(255, 255, 255, 1.0), a)?;
                        rt.DrawLine(
                            Vector2 {
                                X: PAD + 14.0,
                                Y: cy + 1.0,
                            },
                            Vector2 {
                                X: PAD + 23.0,
                                Y: cy + 10.0,
                            },
                            &wc,
                            3.0,
                            None,
                        );
                        rt.DrawLine(
                            Vector2 {
                                X: PAD + 23.0,
                                Y: cy + 10.0,
                            },
                            Vector2 {
                                X: PAD + 39.0,
                                Y: cy - 8.0,
                            },
                            &wc,
                            3.0,
                            None,
                        );
                        let (title, sub) = if self.is_install() {
                            (
                                "WiMac is ready",
                                "Find it in the Start menu. Your shortcuts:",
                            )
                        } else if self.choices.remove_data {
                            (
                                "WiMac was removed",
                                "WiMac and your settings were removed. Thanks for trying the beta.",
                            )
                        } else {
                            (
                                "WiMac was removed",
                                "Your settings were kept, in case you come back. Thanks for trying the beta.",
                            )
                        };
                        text(
                            title,
                            24.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD + 70.0,
                            cy - 30.0,
                            cw - 70.0,
                            text_c,
                            a,
                        )?;
                        text(
                            sub,
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 70.0,
                            cy + 4.0,
                            cw - 70.0,
                            sub_c,
                            a,
                        )?;
                        if self.is_install() {
                            let y = cy + 50.0;
                            let keys = [
                                ("Win+Alt+Space", "Launcher"),
                                ("Win+Alt+,", "WiMac Settings"),
                                ("Win+Alt+← / →", "Snap left / right"),
                                ("Win+Alt+C", "Control Center"),
                                ("Win+Alt+V", "Volume"),
                                ("Win+Alt+M / R", "Minimise / restore"),
                            ];
                            card(rect(PAD, y, W - PAD, y + 3.0 * 36.0 + 16.0), card_c, edge_c)?;
                            for (i, (k, d)) in keys.iter().enumerate() {
                                let col_x = PAD + 18.0 + (i % 2) as f32 * (cw / 2.0);
                                let row_y = y + 14.0 + (i / 2) as f32 * 36.0;
                                rt.FillRoundedRectangle(
                                    &rr(rect(col_x, row_y, col_x + 120.0, row_y + 24.0), 6.0),
                                    &b(edge_c, a * 1.4)?,
                                );
                                text(
                                    k,
                                    12.0,
                                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                    col_x + 10.0,
                                    row_y + 4.0,
                                    110.0,
                                    text_c,
                                    a,
                                )?;
                                text(
                                    d,
                                    12.5,
                                    DWRITE_FONT_WEIGHT_NORMAL,
                                    col_x + 132.0,
                                    row_y + 4.0,
                                    cw / 2.0 - 150.0,
                                    sub_c,
                                    a,
                                )?;
                            }
                        }
                        primary_label = "Finish";
                        back_label = None;
                    }
                    Page::Failed(err) => {
                        let cy = y0 + 46.0;
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: Vector2 {
                                    X: PAD + 26.0,
                                    Y: cy,
                                },
                                radiusX: 26.0,
                                radiusY: 26.0,
                            },
                            &b(danger, a)?,
                        );
                        text(
                            "!",
                            26.0,
                            DWRITE_FONT_WEIGHT_BOLD,
                            PAD + 22.0,
                            cy - 18.0,
                            20.0,
                            col(255, 255, 255, 1.0),
                            a,
                        )?;
                        let what = if self.is_install() {
                            "Setup couldn't finish"
                        } else {
                            "Uninstall couldn't finish"
                        };
                        text(
                            what,
                            24.0,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            PAD + 70.0,
                            cy - 30.0,
                            cw - 70.0,
                            text_c,
                            a,
                        )?;
                        text(
                            "Nothing is left half-done that would affect Windows. Explorer and the taskbar are unaffected.",
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 70.0,
                            cy + 4.0,
                            cw - 70.0,
                            sub_c,
                            a,
                        )?;
                        let y = cy + 56.0;
                        card(rect(PAD, y, W - PAD, y + 90.0), card_c, edge_c)?;
                        text(
                            &err,
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 18.0,
                            y + 14.0,
                            cw - 36.0,
                            text_c,
                            a,
                        )?;
                        let ly = y + 106.0;
                        text(
                            "Report this problem on GitHub",
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            ly,
                            300.0,
                            accent,
                            a,
                        )?;
                        hits.push((
                            rect(PAD - 4.0, ly - 4.0, PAD + 200.0, ly + 20.0),
                            Action::Link(ISSUES_URL),
                        ));
                        primary_label = "Close";
                        back_label = None;
                    }
                    Page::Splash => {}
                }

                // Footer buttons.
                if self.page != Page::Working {
                    let by = H - FOOTER_H + 18.0;
                    let pr = rect(W - PAD - 132.0, by, W - PAD, by + 36.0);
                    let enabled = self.primary_enabled();
                    let pa = if enabled {
                        if self.hover == Some(Action::Primary) {
                            0.88
                        } else {
                            1.0
                        }
                    } else {
                        0.35
                    };
                    rt.FillRoundedRectangle(&rr(pr, 8.0), &b(primary_color, pa * a.max(0.6))?);
                    let lw = primary_label.chars().count() as f32 * 7.2;
                    text(
                        primary_label,
                        13.5,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        pr.left + (132.0 - lw) / 2.0,
                        by + 8.0,
                        132.0,
                        col(255, 255, 255, 1.0),
                        1.0,
                    )?;
                    if enabled {
                        hits.push((pr, Action::Primary));
                    }
                    if let Some(bl) = back_label {
                        let br = rect(pr.left - 112.0, by, pr.left - 12.0, by + 36.0);
                        let fill = if self.hover == Some(Action::Back) {
                            if dark {
                                col(255, 255, 255, 0.12)
                            } else {
                                col(255, 255, 255, 0.9)
                            }
                        } else {
                            card_c
                        };
                        rt.FillRoundedRectangle(&rr(br, 8.0), &b(fill, 1.0)?);
                        rt.DrawRoundedRectangle(&rr(br, 8.0), &b(edge_c, 1.0)?, 1.0, None);
                        let lw = bl.chars().count() as f32 * 7.0;
                        text(
                            bl,
                            13.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            br.left + (100.0 - lw) / 2.0,
                            by + 8.0,
                            100.0,
                            text_c,
                            1.0,
                        )?;
                        hits.push((br, Action::Back));
                    }
                    if self.is_install()
                        && matches!(
                            self.page,
                            Page::Welcome | Page::Terms | Page::Privacy | Page::Options
                        )
                    {
                        text(
                            "Terms",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD,
                            by + 10.0,
                            60.0,
                            sub_c,
                            1.0,
                        )?;
                        hits.push((
                            rect(PAD - 4.0, by + 4.0, PAD + 40.0, by + 30.0),
                            Action::Link(TERMS_URL),
                        ));
                        text(
                            "Privacy",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 56.0,
                            by + 10.0,
                            60.0,
                            sub_c,
                            1.0,
                        )?;
                        hits.push((
                            rect(PAD + 52.0, by + 4.0, PAD + 106.0, by + 30.0),
                            Action::Link(PRIVACY_URL),
                        ));
                        text(
                            "Not affiliated with Apple or Microsoft",
                            11.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            PAD + 122.0,
                            by + 11.0,
                            260.0,
                            sub_c,
                            0.7,
                        )?;
                    }
                }
            }
            rt.EndDraw(None, None)?;
        }
        self.hits = hits;
        self.scroll = scroll;
        self.scroll_max = scroll_max;
        // Keep animating only while something moves.
        let moving = match self.page {
            Page::Splash => true,
            Page::Working => true,
            _ => elapsed < FADE_MS,
        };
        if self.page == Page::Splash && elapsed > SPLASH_MS {
            self.primary();
        } else if !moving && self.animating {
            self.animating = false;
            // SAFETY: our own timer.
            let _ = unsafe { KillTimer(Some(self.hwnd), ANIM_TIMER) };
        }
        Ok(())
    }
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn dip_point(lparam: LPARAM, scale: f32) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
    (x, y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Client area covers the whole window: we draw our own title bar.
        WM_NCCALCSIZE if wparam.0 != 0 => LRESULT(0),
        WM_NCHITTEST => {
            let mut rc = RECT::default();
            // SAFETY: valid out-pointer.
            let _ =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc) };
            let scale = with(|s| s.scale()).unwrap_or(1.0);
            let x = ((lparam.0 & 0xFFFF) as i16 as i32 - rc.left) as f32 / scale;
            let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - rc.top) as f32 / scale;
            let on_control = with(|s| s.hit(x, y).is_some()).unwrap_or(false);
            if y < TITLE_H && !on_control {
                LRESULT(HTCAPTION as isize)
            } else {
                LRESULT(HTCLIENT as isize)
            }
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: paired with EndPaint below.
            unsafe { BeginPaint(hwnd, &mut ps) };
            let _ = with(|s| s.paint());
            // SAFETY: paired with BeginPaint.
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_SIZE => {
            with(|s| {
                let _ = s.ensure_target();
                s.redraw();
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == ANIM_TIMER => {
            with(|s| s.redraw());
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            with(|s| {
                let (x, y) = dip_point(lparam, s.scale());
                let h = s.hit(x, y);
                if h != s.hover {
                    s.hover = h;
                    s.redraw();
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let hand = with(|s| s.hover.is_some()).unwrap_or(false);
            // SAFETY: system cursors.
            unsafe {
                if let Ok(c) = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(c));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            with(|s| {
                let (x, y) = dip_point(lparam, s.scale());
                if let Some(a) = s.hit(x, y) {
                    s.act(a);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            with(|s| {
                if s.page == Page::Terms {
                    s.scroll = (s.scroll - delta / 120.0 * 48.0).clamp(0.0, s.scroll_max);
                    s.redraw();
                }
            });
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            with(|s| match vk {
                v if v == VK_RETURN.0 => s.primary(),
                v if v == VK_ESCAPE.0 || v == VK_LEFT.0 => s.back(),
                v if v == VK_SPACE.0 => match s.page {
                    Page::Terms => s.act(Action::Accept),
                    Page::Options => s.act(Action::Login),
                    Page::Confirm => s.act(Action::RemoveData),
                    _ => {}
                },
                v if v == VK_DOWN.0 || v == VK_UP.0 => {
                    if s.page == Page::Terms {
                        let d = if v == VK_DOWN.0 { 40.0 } else { -40.0 };
                        s.scroll = (s.scroll + d).clamp(0.0, s.scroll_max);
                        s.redraw();
                    }
                }
                _ => {}
            });
            LRESULT(0)
        }
        WM_APP_DONE => {
            with(|s| {
                let r = s.outcome.lock().ok().and_then(|mut o| o.take());
                match r {
                    Some(Ok(())) => s.go(Page::Done),
                    Some(Err(e)) => s.go(Page::Failed(e)),
                    None => s.go(Page::Failed("Setup stopped unexpectedly.".into())),
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            // SAFETY: for WM_DPICHANGED, lparam points to the suggested RECT.
            let r = unsafe { &*(lparam.0 as *const RECT) };
            with(|s| {
                s.dpi = dpi;
                s.rt = None;
            });
            // SAFETY: resizing our own window to the system's suggestion.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            LRESULT(0)
        }
        WM_CLOSE => {
            with(|s| s.close());
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Show the setup window and run `work` when the user confirms. Returns
/// `Some(choices)` when the work completed and the user clicked Finish,
/// `None` when cancelled or failed.
pub fn run(mode: Mode, defaults: Choices, work: Work) -> Option<Choices> {
    // SAFETY: process-wide DPI mode, set before any window exists.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: plain factory creation.
    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
    // SAFETY: plain factory creation.
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
    // SAFETY: module handle of this exe; class registered once per process.
    let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = w!("WiMacSetup");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: valid class description.
    unsafe { RegisterClassExW(&wc) };

    // Centre on the primary monitor's work area, sized for its DPI.
    // SAFETY: plain monitor queries.
    let (x, y, wpx, hpx, dpi) = unsafe {
        let mon = MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(
            mon,
            windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut dx,
            &mut dy,
        );
        let s = dx as f32 / 96.0;
        let (wpx, hpx) = ((W * s) as i32, (H * s) as i32);
        let wa = mi.rcWork;
        (
            wa.left + (wa.right - wa.left - wpx) / 2,
            wa.top + (wa.bottom - wa.top - hpx) / 2,
            wpx,
            hpx,
            dx,
        )
    };
    let title = HSTRING::from("WiMac Setup");
    // SAFETY: registered class; the window is destroyed before returning.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class,
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            x,
            y,
            wpx,
            hpx,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    }
    .ok()?;
    let dark = system_dark();
    // SAFETY: pointers to live locals of the stated sizes; failures are cosmetic.
    let glass = unsafe {
        let d = BOOL::from(dark);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, 4);
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            std::mem::size_of_val(&corner) as u32,
        );
        let m = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        let backdrop: DWM_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_ok()
    };
    // SAFETY: valid window.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(dpi);
    let state = State {
        hwnd,
        mode,
        page: Page::Splash,
        page_start: Instant::now(),
        choices: defaults,
        accepted: false,
        scroll: 0.0,
        scroll_max: 0.0,
        hover: None,
        hits: Vec::new(),
        work: Some(work),
        outcome: Arc::new(Mutex::new(None)),
        factory,
        dwrite,
        rt: None,
        theme: Theme { dark, glass },
        dpi,
        animating: false,
        finished: None,
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    with(|s| s.start_anim());
    // SAFETY: our own window, shown once its state is in place.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNORMAL) };
    let mut msg = MSG::default();
    // SAFETY: standard message loop for this thread's windows.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let result = STATE
        .with(|s| s.borrow_mut().take())
        .and_then(|s| s.finished);
    match result {
        Some((true, choices)) => Some(choices),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_render_as_plain_text() {
        let t = plain_text("# Title\n\n**Bold** and `code`\n## Sub");
        assert_eq!(t, "Title\n\nBold and code\nSub");
        assert!(plain_text(TERMS).contains("Beta software"));
    }

    #[test]
    fn easing_is_bounded() {
        assert_eq!(ease(-1.0), 0.0);
        assert_eq!(ease(2.0), 1.0);
        assert!(ease(0.5) > 0.5);
    }
}
