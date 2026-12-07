//! The setup window: a borderless popup with Windows 11 rounded corners and
//! an acrylic system backdrop, drawn with Direct2D/DirectWrite.
//!
//! Layout follows the familiar desktop-installer pattern: a sidebar with the
//! wordmark and the list of steps, one content pane, and "Go Back" /
//! "Continue" at the bottom right. Minimal by design: one accent colour,
//! hairlines instead of cards, no decorative icons.
//!
//! Install: splash → introduction → license → privacy → options →
//! installation → summary. Uninstall: splash → confirm → removal → summary.
//!
//! Keyboard: Enter = Continue, Esc = Go Back / close, Space = the page's
//! checkbox or first switch, Up/Down and the wheel scroll the license.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Bitmap, ID2D1Brush, ID2D1Factory,
    ID2D1HwndRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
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
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_UP};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetMessageW, GetWindowRect, HTCAPTION, HTCLIENT, IDC_ARROW, IDC_HAND, KillTimer,
    LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOZORDER, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos,
    ShowWindow, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SIZE,
    WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
};
use windows_core::{BOOL, HSTRING, PCWSTR, w};
use windows_numerics::Vector2;

/// Worker finished (the result is in the shared slot).
const WM_APP_DONE: u32 = WM_APP + 1;
const ANIM_TIMER: usize = 1;
const W: f32 = 720.0;
const H: f32 = 470.0;
const SIDEBAR: f32 = 208.0;
const X0: f32 = SIDEBAR + 36.0;
const RIGHT: f32 = W - 36.0;
const FOOTER_Y: f32 = H - 64.0;
const DRAG_H: f32 = 40.0;
const SPLASH_MS: f32 = 1300.0;
const FADE_MS: f32 = 180.0;

const TERMS: &str = include_str!("../../../legal/TERMS.md");
const LOGO_DARK: &[u8] = include_bytes!("../assets/wordmark-dark.png");
const LOGO_LIGHT: &[u8] = include_bytes!("../assets/wordmark-light.png");
/// Wordmark aspect ratio (width / height) of the assets above.
const LOGO_RATIO: f32 = 600.0 / 170.0;
const PRIVACY_URL: &str = "https://github.com/spiicez21/WiMac/blob/main/legal/PRIVACY.md";
const ISSUES_URL: &str = "https://github.com/spiicez21/WiMac/issues";

/// Pure: how a shortcut reads, given whether Win+Alt+key is free.
pub fn shortcut_label(free: bool, key: &str) -> String {
    if free {
        format!("Win + Alt + {key}")
    } else {
        format!("Ctrl + Win + Alt + {key}")
    }
}

/// The shortcut WiMac will use for `vk`: Win+Alt if no other app owns it,
/// otherwise WiMac's Ctrl+Win+Alt fallback. Probed by registering and
/// releasing it at once (WiMac isn't running while setup finishes).
fn shortcut(vk: u32, key: &str) -> String {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_NOREPEAT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
    };
    // SAFETY: a thread hotkey registered and immediately released.
    let free = unsafe {
        let ok = RegisterHotKey(None, 0x7F00, MOD_WIN | MOD_ALT | MOD_NOREPEAT, vk).is_ok();
        if ok {
            let _ = UnregisterHotKey(None, 0x7F00);
        }
        ok
    };
    shortcut_label(free, key)
}

/// Pure: Markdown source → plain readable text for the license box.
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
    /// Install or update into `dir`.
    Install {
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

/// Pure: the sidebar steps for a mode, and which one `page` belongs to.
fn steps(install: bool, page: &Page) -> (Vec<&'static str>, usize) {
    if install {
        let i = match page {
            Page::Splash | Page::Welcome => 0,
            Page::Terms => 1,
            Page::Privacy => 2,
            Page::Options | Page::Confirm => 3,
            Page::Working => 4,
            Page::Done | Page::Failed(_) => 5,
        };
        (
            vec![
                "Introduction",
                "License",
                "Privacy",
                "Options",
                "Installation",
                "Summary",
            ],
            i,
        )
    } else {
        let i = match page {
            Page::Working => 1,
            Page::Done | Page::Failed(_) => 2,
            _ => 0,
        };
        (vec!["Confirm", "Removal", "Summary"], i)
    }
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
    wic: Option<IWICImagingFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    logo: Option<ID2D1Bitmap>,
    dark: bool,
    glass: bool,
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

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn system_dark() -> bool {
    let mut val = 1u32;
    let mut len = 4u32;
    // SAFETY: valid out-buffer of the stated size; read-only query.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut len),
        )
    }
    .is_ok();
    ok && val == 0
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

/// Colours for the current theme.
struct Palette {
    base: D2D1_COLOR_F,
    sidebar: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    secondary: D2D1_COLOR_F,
    tertiary: D2D1_COLOR_F,
    hairline: D2D1_COLOR_F,
    field: D2D1_COLOR_F,
    hover: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
    danger: D2D1_COLOR_F,
}

fn palette(dark: bool, glass: bool) -> Palette {
    let a = |x: f32| if glass { x } else { 1.0 };
    if dark {
        Palette {
            base: col(28, 28, 32, a(0.46)),
            sidebar: col(255, 255, 255, 0.035),
            text: col(255, 255, 255, 0.92),
            secondary: col(255, 255, 255, 0.60),
            tertiary: col(255, 255, 255, 0.34),
            hairline: col(255, 255, 255, 0.09),
            field: col(0, 0, 0, 0.22),
            hover: col(255, 255, 255, 0.07),
            accent: col(0x3B, 0x82, 0xD6, 1.0),
            danger: col(0xE5, 0x48, 0x4D, 1.0),
        }
    } else {
        Palette {
            base: col(250, 250, 252, a(0.55)),
            sidebar: col(0, 0, 0, 0.03),
            text: col(0, 0, 0, 0.86),
            secondary: col(0, 0, 0, 0.55),
            tertiary: col(0, 0, 0, 0.30),
            hairline: col(0, 0, 0, 0.09),
            field: col(255, 255, 255, 0.70),
            hover: col(0, 0, 0, 0.05),
            accent: col(0x1F, 0x6F, 0xD0, 1.0),
            danger: col(0xD6, 0x36, 0x3B, 1.0),
        }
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
        self.redraw();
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
        match self.page {
            Page::Terms => self.go(Page::Welcome),
            Page::Privacy => self.go(Page::Terms),
            Page::Options => self.go(Page::Privacy),
            _ => self.close(),
        }
    }

    fn close(&mut self) {
        if self.page == Page::Working {
            return; // can't stop midway
        }
        self.finished = Some((self.page == Page::Done, self.choices));
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn start_work(&mut self) {
        let Some(work) = self.work.take() else {
            return;
        };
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
        unsafe { GetClientRect(self.hwnd, &mut rc)? };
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
        let rt = unsafe { self.factory.CreateHwndRenderTarget(&props, &hwnd_props)? };
        self.logo = self.load_logo(&rt);
        self.rt = Some(rt);
        Ok(())
    }

    /// Decode the embedded wordmark for this theme into a bitmap for `rt`.
    fn load_logo(&self, rt: &ID2D1HwndRenderTarget) -> Option<ID2D1Bitmap> {
        let wic = self.wic.as_ref()?;
        let bytes = if self.dark { LOGO_DARK } else { LOGO_LIGHT };
        // SAFETY: WIC objects used only within this call; `bytes` is static.
        unsafe {
            let stream = wic.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = wic
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let converter = wic.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .ok()?;
            rt.CreateBitmapFromWicBitmap(&converter, None).ok()
        }
    }

    fn font(
        &self,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        display: bool,
    ) -> windows_core::Result<IDWriteTextFormat> {
        let family = if display {
            w!("Segoe UI Variable Display")
        } else {
            w!("Segoe UI Variable Text")
        };
        // SAFETY: static family name; the format is immutable once created.
        unsafe {
            self.dwrite.CreateTextFormat(
                family,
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
        let mut hits: Vec<(D2D_RECT_F, Action)> = Vec::new();
        let mut scroll = self.scroll;
        let mut scroll_max = self.scroll_max;
        let p = palette(self.dark, self.glass);
        let elapsed = self.page_start.elapsed().as_secs_f32() * 1000.0;
        let fade = ease(elapsed / FADE_MS);
        let (step_names, step) = steps(self.is_install(), &self.page);
        let install = self.is_install();

        // SAFETY: paired BeginDraw/EndDraw on our own target; resources are
        // created and used only between them.
        unsafe {
            rt.BeginDraw();
            rt.SetDpi(self.dpi as f32, self.dpi as f32);
            rt.Clear(Some(&col(0, 0, 0, 0.0)));
            let brush = |c: D2D1_COLOR_F, a: f32| -> windows_core::Result<ID2D1Brush> {
                let mut c = c;
                c.a *= a;
                Ok(rt.CreateSolidColorBrush(&c, None)?.into())
            };
            rt.FillRectangle(&rect(0.0, 0.0, W, H), &brush(p.base, 1.0)?);

            // Text helper: draws wrapped text, returns its height.
            let text = |s: &str,
                        size: f32,
                        weight: DWRITE_FONT_WEIGHT,
                        display: bool,
                        x: f32,
                        y: f32,
                        width: f32,
                        c: D2D1_COLOR_F,
                        a: f32|
             -> windows_core::Result<f32> {
                let fmt = self.font(size, weight, display)?;
                let wide: Vec<u16> = s.encode_utf16().collect();
                let layout = self.dwrite.CreateTextLayout(&wide, &fmt, width, 10_000.0)?;
                let mut m = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut m)?;
                rt.DrawTextLayout(v(x, y), &layout, &brush(c, a)?, D2D1_DRAW_TEXT_OPTIONS_NONE);
                Ok(m.height)
            };
            let text_width = |s: &str, size: f32, weight: DWRITE_FONT_WEIGHT| -> f32 {
                let Ok(fmt) = self.font(size, weight, false) else {
                    return 0.0;
                };
                let wide: Vec<u16> = s.encode_utf16().collect();
                let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &fmt, 2000.0, 100.0) else {
                    return 0.0;
                };
                let mut m = DWRITE_TEXT_METRICS::default();
                let _ = layout.GetMetrics(&mut m);
                m.widthIncludingTrailingWhitespace
            };
            let logo = |x: f32, y: f32, width: f32, a: f32| {
                if let Some(bmp) = &self.logo {
                    let r = rect(x, y, x + width, y + width / LOGO_RATIO);
                    rt.DrawBitmap(
                        bmp,
                        Some(&r),
                        a,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            };

            if self.page == Page::Splash {
                // Wordmark fades and settles in, nothing else.
                let t = ease(elapsed / 700.0);
                let width = 220.0 + 16.0 * t;
                let x = (W - width) / 2.0;
                let y = (H - width / LOGO_RATIO) / 2.0 - 10.0 + (1.0 - t) * 6.0;
                logo(x, y, width, t);
                let ta = ease((elapsed - 500.0) / 400.0);
                let beta = "Public beta";
                let bw = text_width(beta, 12.0, DWRITE_FONT_WEIGHT_NORMAL);
                text(
                    beta,
                    12.0,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    false,
                    (W - bw) / 2.0,
                    y + width / LOGO_RATIO + 22.0,
                    200.0,
                    p.tertiary,
                    ta,
                )?;
            } else {
                // ---- Sidebar ----
                rt.FillRectangle(&rect(0.0, 0.0, SIDEBAR, H), &brush(p.sidebar, 1.0)?);
                rt.FillRectangle(
                    &rect(SIDEBAR, 0.0, SIDEBAR + 1.0, H),
                    &brush(p.hairline, 1.0)?,
                );
                logo(28.0, 40.0, 116.0, 1.0);
                let mut y = 112.0;
                for (i, name) in step_names.iter().enumerate() {
                    let (dot, label, weight) = match i.cmp(&step) {
                        std::cmp::Ordering::Less => {
                            (p.secondary, p.secondary, DWRITE_FONT_WEIGHT_NORMAL)
                        }
                        std::cmp::Ordering::Equal => {
                            (p.accent, p.text, DWRITE_FONT_WEIGHT_SEMI_BOLD)
                        }
                        std::cmp::Ordering::Greater => {
                            (p.tertiary, p.tertiary, DWRITE_FONT_WEIGHT_NORMAL)
                        }
                    };
                    let c = v(34.0, y + 9.5);
                    if i <= step {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: c,
                                radiusX: 3.5,
                                radiusY: 3.5,
                            },
                            &brush(dot, 1.0)?,
                        );
                    } else {
                        rt.DrawEllipse(
                            &D2D1_ELLIPSE {
                                point: c,
                                radiusX: 3.0,
                                radiusY: 3.0,
                            },
                            &brush(dot, 1.0)?,
                            1.0,
                            None,
                        );
                    }
                    text(
                        name,
                        13.0,
                        weight,
                        false,
                        50.0,
                        y,
                        SIDEBAR - 60.0,
                        label,
                        1.0,
                    )?;
                    y += 30.0;
                }
                let version = wimac_core::version::display();
                text(
                    &version,
                    11.5,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    false,
                    28.0,
                    H - 40.0,
                    SIDEBAR - 40.0,
                    p.tertiary,
                    1.0,
                )?;

                // ---- Close button ----
                if self.page != Page::Working {
                    let cr = rect(W - 44.0, 12.0, W - 16.0, 40.0);
                    if self.hover == Some(Action::Close) {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: v(W - 30.0, 26.0),
                                radiusX: 13.0,
                                radiusY: 13.0,
                            },
                            &brush(p.hover, 1.0)?,
                        );
                    }
                    let xb = brush(p.secondary, 1.0)?;
                    rt.DrawLine(v(W - 34.5, 21.5), v(W - 25.5, 30.5), &xb, 1.2, None);
                    rt.DrawLine(v(W - 25.5, 21.5), v(W - 34.5, 30.5), &xb, 1.2, None);
                    hits.push((cr, Action::Close));
                }

                // ---- Content ----
                let a = fade;
                let top = 48.0 + (1.0 - fade) * 6.0;
                let cw = RIGHT - X0;
                let title = |s: &str| {
                    text(
                        s,
                        22.0,
                        DWRITE_FONT_WEIGHT_SEMI_BOLD,
                        true,
                        X0,
                        top,
                        cw,
                        p.text,
                        a,
                    )
                };
                let body = |s: &str, y: f32| {
                    text(
                        s,
                        13.5,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        false,
                        X0,
                        y,
                        cw,
                        p.secondary,
                        a,
                    )
                };
                // A switch in the system style; `x` is its left edge.
                let switch = |x: f32, y: f32, on: bool| -> windows_core::Result<()> {
                    let r = rect(x, y, x + 36.0, y + 20.0);
                    if on {
                        rt.FillRoundedRectangle(&rr(r, 10.0), &brush(p.accent, a)?);
                    } else {
                        rt.FillRoundedRectangle(&rr(r, 10.0), &brush(p.hover, a * 1.6)?);
                        rt.DrawRoundedRectangle(
                            &rr(r, 10.0),
                            &brush(p.hairline, a * 1.5)?,
                            1.0,
                            None,
                        );
                    }
                    let kx = if on { x + 26.0 } else { x + 10.0 };
                    rt.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: v(kx, y + 10.0),
                            radiusX: 7.5,
                            radiusY: 7.5,
                        },
                        &brush(col(255, 255, 255, 1.0), a)?,
                    );
                    Ok(())
                };
                // A grouped list of rows with hairline separators.
                let group = |y: f32, h: f32| -> windows_core::Result<()> {
                    let r = rect(X0, y, RIGHT, y + h);
                    rt.FillRoundedRectangle(&rr(r, 8.0), &brush(p.field, a)?);
                    rt.DrawRoundedRectangle(&rr(r, 8.0), &brush(p.hairline, a)?, 1.0, None);
                    Ok(())
                };

                let mut primary = "Continue";
                let mut back: Option<&str> = Some("Go Back");
                let mut primary_color = p.accent;

                match self.page.clone() {
                    Page::Welcome => {
                        let upgrade = matches!(self.mode, Mode::Install { upgrade: true, .. });
                        let h = title(if upgrade {
                            "Update WiMac"
                        } else {
                            "Welcome to WiMac"
                        })?;
                        let mut y = top + h + 14.0;
                        for para in [
                            "WiMac adds a menu bar, dock, launcher and media island to Windows 11, with a design inspired by macOS.",
                            "It runs alongside Explorer and the Windows taskbar. Nothing is replaced, and you can quit or uninstall WiMac at any time.",
                            "This installer will guide you through the steps to set it up for your account.",
                        ] {
                            y += body(para, y)? + 12.0;
                        }
                        // Quiet beta note.
                        y += 8.0;
                        let tag = "BETA";
                        let tw = text_width(tag, 10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD);
                        let pill = rect(X0, y, X0 + tw + 14.0, y + 19.0);
                        rt.DrawRoundedRectangle(&rr(pill, 9.5), &brush(p.secondary, a)?, 1.0, None);
                        text(
                            tag,
                            10.5,
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            false,
                            X0 + 7.0,
                            y + 2.5,
                            60.0,
                            p.secondary,
                            a,
                        )?;
                        text(
                            "This is a public beta, so expect rough edges.",
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            pill.right + 10.0,
                            y + 1.0,
                            cw - 80.0,
                            p.secondary,
                            a,
                        )?;
                        back = None;
                    }
                    Page::Terms => {
                        let h = title("Software License Agreement")?;
                        let box_top = top + h + 16.0;
                        let box_bottom = FOOTER_Y - 48.0;
                        let r = rect(X0, box_top, RIGHT, box_bottom);
                        group(box_top, box_bottom - box_top)?;
                        let fmt = self.font(12.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;
                        let wide: Vec<u16> = plain_text(TERMS).encode_utf16().collect();
                        let layout =
                            self.dwrite
                                .CreateTextLayout(&wide, &fmt, cw - 36.0, 10_000.0)?;
                        let mut m = DWRITE_TEXT_METRICS::default();
                        layout.GetMetrics(&mut m)?;
                        let view = box_bottom - box_top - 28.0;
                        scroll_max = (m.height - view).max(0.0);
                        scroll = scroll.clamp(0.0, scroll_max);
                        rt.PushAxisAlignedClip(
                            &rect(r.left + 1.0, r.top + 12.0, r.right - 1.0, r.bottom - 12.0),
                            D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        );
                        rt.DrawTextLayout(
                            v(X0 + 16.0, box_top + 14.0 - scroll),
                            &layout,
                            &brush(p.secondary, a)?,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                        rt.PopAxisAlignedClip();
                        if scroll_max > 0.0 {
                            let track = box_bottom - box_top - 20.0;
                            let thumb = (view / m.height * track).max(28.0);
                            let ty = box_top + 10.0 + (track - thumb) * (scroll / scroll_max);
                            rt.FillRoundedRectangle(
                                &rr(rect(RIGHT - 8.0, ty, RIGHT - 4.0, ty + thumb), 2.0),
                                &brush(p.tertiary, a)?,
                            );
                        }
                        // Agreement checkbox.
                        let cy = box_bottom + 16.0;
                        let cb = rect(X0, cy, X0 + 16.0, cy + 16.0);
                        if self.accepted {
                            rt.FillRoundedRectangle(&rr(cb, 4.0), &brush(p.accent, a)?);
                            let wb = brush(col(255, 255, 255, 1.0), a)?;
                            rt.DrawLine(
                                v(X0 + 4.0, cy + 8.5),
                                v(X0 + 7.0, cy + 11.5),
                                &wb,
                                1.6,
                                None,
                            );
                            rt.DrawLine(
                                v(X0 + 7.0, cy + 11.5),
                                v(X0 + 12.5, cy + 5.0),
                                &wb,
                                1.6,
                                None,
                            );
                        } else {
                            rt.DrawRoundedRectangle(
                                &rr(cb, 4.0),
                                &brush(p.tertiary, a)?,
                                1.0,
                                None,
                            );
                        }
                        text(
                            "I agree to the terms of the license",
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0 + 26.0,
                            cy - 1.0,
                            320.0,
                            p.text,
                            a,
                        )?;
                        hits.push((
                            rect(X0 - 4.0, cy - 6.0, X0 + 260.0, cy + 22.0),
                            Action::Accept,
                        ));
                    }
                    Page::Privacy => {
                        let h = title("Your privacy")?;
                        let mut y = top + h + 14.0;
                        y += body(
                            "WiMac collects nothing and sends nothing. Everything stays on this PC.",
                            y,
                        )? + 18.0;
                        let rows = [
                            (
                                "No telemetry",
                                "No analytics, tracking, accounts or network connections of its own.",
                            ),
                            (
                                "Reads only what it shows",
                                "Now playing, new notifications and system status, kept in memory.",
                            ),
                            (
                                "Local settings and logs",
                                "Stored in your account. Logs never include notification text or window titles.",
                            ),
                            (
                                "Diagnostics on request",
                                "An export you create yourself in Settings. Nothing is uploaded.",
                            ),
                        ];
                        let row_h = 52.0;
                        group(y, rows.len() as f32 * row_h)?;
                        for (i, (t, d)) in rows.iter().enumerate() {
                            let ry = y + i as f32 * row_h;
                            if i > 0 {
                                rt.FillRectangle(
                                    &rect(X0 + 16.0, ry, RIGHT, ry + 1.0),
                                    &brush(p.hairline, a)?,
                                );
                            }
                            text(
                                t,
                                13.0,
                                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                                false,
                                X0 + 16.0,
                                ry + 8.0,
                                cw - 32.0,
                                p.text,
                                a,
                            )?;
                            text(
                                d,
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                false,
                                X0 + 16.0,
                                ry + 27.0,
                                cw - 32.0,
                                p.secondary,
                                a,
                            )?;
                        }
                        let ly = y + rows.len() as f32 * row_h + 14.0;
                        let label = "Read the privacy policy";
                        text(
                            label,
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0,
                            ly,
                            300.0,
                            p.accent,
                            a,
                        )?;
                        let lw = text_width(label, 12.5, DWRITE_FONT_WEIGHT_NORMAL);
                        hits.push((
                            rect(X0 - 2.0, ly - 2.0, X0 + lw + 2.0, ly + 20.0),
                            Action::Link(PRIVACY_URL),
                        ));
                    }
                    Page::Options => {
                        let (dir, upgrade) = match &self.mode {
                            Mode::Install { dir, upgrade } => (dir.display().to_string(), *upgrade),
                            Mode::Uninstall { dir } => (dir.display().to_string(), false),
                        };
                        let h = title("Installation options")?;
                        let y = top + h + 18.0;
                        let rows = [
                            (
                                "Start WiMac when you sign in",
                                "You can change this later in Task Manager.",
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
                        let row_h = 56.0;
                        group(y, rows.len() as f32 * row_h)?;
                        for (i, (t, d, on, act)) in rows.iter().enumerate() {
                            let ry = y + i as f32 * row_h;
                            let r = rect(X0, ry, RIGHT, ry + row_h);
                            if i > 0 {
                                rt.FillRectangle(
                                    &rect(X0 + 16.0, ry, RIGHT, ry + 1.0),
                                    &brush(p.hairline, a)?,
                                );
                            }
                            text(
                                t,
                                13.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                false,
                                X0 + 16.0,
                                ry + 9.0,
                                cw - 90.0,
                                p.text,
                                a,
                            )?;
                            text(
                                d,
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                false,
                                X0 + 16.0,
                                ry + 29.0,
                                cw - 90.0,
                                p.secondary,
                                a,
                            )?;
                            switch(RIGHT - 52.0, ry + 18.0, *on)?;
                            hits.push((r, *act));
                        }
                        let mut ly = y + rows.len() as f32 * row_h + 22.0;
                        text(
                            "Location",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0,
                            ly,
                            120.0,
                            p.secondary,
                            a,
                        )?;
                        ly += 18.0;
                        ly += text(
                            &dir,
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0,
                            ly,
                            cw,
                            p.text,
                            a,
                        )? + 6.0;
                        let note = if upgrade {
                            "WiMac will close while it updates. Your settings are kept."
                        } else {
                            "Installs for your account only. No administrator rights needed."
                        };
                        text(
                            note,
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0,
                            ly,
                            cw,
                            p.secondary,
                            a,
                        )?;
                        primary = if upgrade { "Update" } else { "Install" };
                    }
                    Page::Confirm => {
                        let dir = match &self.mode {
                            Mode::Uninstall { dir } | Mode::Install { dir, .. } => {
                                dir.display().to_string()
                            }
                        };
                        let h = title("Uninstall WiMac")?;
                        let mut y = top + h + 14.0;
                        y += body(
                            "WiMac will close, and these will be removed from your account:",
                            y,
                        )? + 12.0;
                        for line in [
                            format!("Program files in {dir}"),
                            "The Start menu shortcut and the Installed apps entry".to_string(),
                            "Start at sign-in, if it was turned on".to_string(),
                        ] {
                            y += text(
                                &format!("–  {line}"),
                                12.5,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                false,
                                X0 + 4.0,
                                y,
                                cw - 8.0,
                                p.secondary,
                                a,
                            )? + 6.0;
                        }
                        y += 14.0;
                        let row_h = 56.0;
                        group(y, row_h)?;
                        text(
                            "Also delete settings and logs",
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0 + 16.0,
                            y + 9.0,
                            cw - 90.0,
                            p.text,
                            a,
                        )?;
                        text(
                            "Otherwise they're kept, so reinstalling restores them.",
                            12.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0 + 16.0,
                            y + 29.0,
                            cw - 90.0,
                            p.secondary,
                            a,
                        )?;
                        switch(RIGHT - 52.0, y + 18.0, self.choices.remove_data)?;
                        hits.push((rect(X0, y, RIGHT, y + row_h), Action::RemoveData));
                        if self.choices.remove_data {
                            text(
                                "Your WiMac settings will be permanently deleted.",
                                12.0,
                                DWRITE_FONT_WEIGHT_NORMAL,
                                false,
                                X0,
                                y + row_h + 10.0,
                                cw,
                                p.danger,
                                a,
                            )?;
                        }
                        primary = "Uninstall";
                        primary_color = p.danger;
                        back = Some("Cancel");
                    }
                    Page::Working => {
                        let h = title(if install {
                            "Installing…"
                        } else {
                            "Removing…"
                        })?;
                        let y = top + h + 14.0;
                        body(
                            if install {
                                "Setting up WiMac for your account. This takes a few seconds."
                            } else {
                                "Removing WiMac from your account."
                            },
                            y,
                        )?;
                        let track = rect(X0, y + 52.0, RIGHT, y + 56.0);
                        rt.FillRoundedRectangle(&rr(track, 2.0), &brush(p.hairline, 1.5)?);
                        let t = (elapsed / 1200.0).fract();
                        let seg = cw * 0.28;
                        let x = X0 - seg + (cw + seg) * ease(t);
                        rt.PushAxisAlignedClip(&track, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                        rt.FillRoundedRectangle(
                            &rr(rect(x, track.top, x + seg, track.bottom), 2.0),
                            &brush(p.accent, 1.0)?,
                        );
                        rt.PopAxisAlignedClip();
                        back = None;
                    }
                    Page::Done => {
                        let h = title(if install {
                            "Installation complete"
                        } else {
                            "WiMac was removed"
                        })?;
                        let mut y = top + h + 14.0;
                        if install {
                            y += body(
                                "WiMac is installed. Find it in the Start menu. A few shortcuts to get started:",
                                y,
                            )? + 18.0;
                            // What WiMac will actually get on this PC: another
                            // app may own the Win+Alt version (see `shortcut`).
                            let keys = [
                                (shortcut(0x20, "Space"), "Launcher"),
                                (shortcut(0x54, "T"), "Widgets"),
                                (shortcut(0xBC, ","), "WiMac Settings"),
                                (shortcut(0x25, "← →"), "Snap windows"),
                            ];
                            let row_h = 36.0;
                            group(y, keys.len() as f32 * row_h)?;
                            for (i, (k, d)) in keys.iter().enumerate() {
                                let ry = y + i as f32 * row_h;
                                if i > 0 {
                                    rt.FillRectangle(
                                        &rect(X0 + 16.0, ry, RIGHT, ry + 1.0),
                                        &brush(p.hairline, a)?,
                                    );
                                }
                                text(
                                    d,
                                    13.0,
                                    DWRITE_FONT_WEIGHT_NORMAL,
                                    false,
                                    X0 + 16.0,
                                    ry + 9.0,
                                    200.0,
                                    p.text,
                                    a,
                                )?;
                                let kw = text_width(k, 12.5, DWRITE_FONT_WEIGHT_NORMAL);
                                text(
                                    &k,
                                    12.5,
                                    DWRITE_FONT_WEIGHT_NORMAL,
                                    false,
                                    RIGHT - 16.0 - kw,
                                    ry + 9.5,
                                    kw + 4.0,
                                    p.secondary,
                                    a,
                                )?;
                            }
                        } else {
                            let msg = if self.choices.remove_data {
                                "WiMac and its settings were removed. Thanks for trying the beta."
                            } else {
                                "WiMac was removed. Your settings were kept in case you come back. Thanks for trying the beta."
                            };
                            body(msg, y)?;
                        }
                        primary = "Done";
                        back = None;
                    }
                    Page::Failed(err) => {
                        let h = title(if install {
                            "Installation failed"
                        } else {
                            "Uninstall failed"
                        })?;
                        let mut y = top + h + 14.0;
                        y += body(
                            "Nothing that affects Windows was changed. Explorer and the taskbar keep working.",
                            y,
                        )? + 16.0;
                        let fmt = self.font(12.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;
                        let wide: Vec<u16> = err.encode_utf16().collect();
                        let layout =
                            self.dwrite
                                .CreateTextLayout(&wide, &fmt, cw - 32.0, 10_000.0)?;
                        let mut m = DWRITE_TEXT_METRICS::default();
                        layout.GetMetrics(&mut m)?;
                        group(y, m.height + 24.0)?;
                        rt.DrawTextLayout(
                            v(X0 + 16.0, y + 12.0),
                            &layout,
                            &brush(p.text, a)?,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                        let ly = y + m.height + 40.0;
                        let label = "Report this problem";
                        text(
                            label,
                            12.5,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            X0,
                            ly,
                            300.0,
                            p.accent,
                            a,
                        )?;
                        let lw = text_width(label, 12.5, DWRITE_FONT_WEIGHT_NORMAL);
                        hits.push((
                            rect(X0 - 2.0, ly - 2.0, X0 + lw + 2.0, ly + 20.0),
                            Action::Link(ISSUES_URL),
                        ));
                        primary = "Close";
                        back = None;
                    }
                    Page::Splash => {}
                }

                // ---- Footer ----
                rt.FillRectangle(
                    &rect(SIDEBAR + 1.0, FOOTER_Y, W, FOOTER_Y + 1.0),
                    &brush(p.hairline, 1.0)?,
                );
                if self.page != Page::Working {
                    let by = FOOTER_Y + 16.0;
                    let pw = text_width(primary, 13.0, DWRITE_FONT_WEIGHT_NORMAL).max(56.0) + 36.0;
                    let pr = rect(RIGHT - pw, by, RIGHT, by + 32.0);
                    let enabled = self.primary_enabled();
                    let pa = if !enabled {
                        0.4
                    } else if self.hover == Some(Action::Primary) {
                        0.88
                    } else {
                        1.0
                    };
                    rt.FillRoundedRectangle(&rr(pr, 7.0), &brush(primary_color, pa)?);
                    let lw = text_width(primary, 13.0, DWRITE_FONT_WEIGHT_NORMAL);
                    text(
                        primary,
                        13.0,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        false,
                        pr.left + (pw - lw) / 2.0,
                        by + 7.0,
                        pw,
                        col(255, 255, 255, 1.0),
                        1.0,
                    )?;
                    if enabled {
                        hits.push((pr, Action::Primary));
                    }
                    if let Some(label) = back {
                        let bw =
                            text_width(label, 13.0, DWRITE_FONT_WEIGHT_NORMAL).max(56.0) + 36.0;
                        let br = rect(pr.left - 10.0 - bw, by, pr.left - 10.0, by + 32.0);
                        if self.hover == Some(Action::Back) {
                            rt.FillRoundedRectangle(&rr(br, 7.0), &brush(p.hover, 1.0)?);
                        }
                        rt.DrawRoundedRectangle(&rr(br, 7.0), &brush(p.hairline, 1.6)?, 1.0, None);
                        let lw = text_width(label, 13.0, DWRITE_FONT_WEIGHT_NORMAL);
                        text(
                            label,
                            13.0,
                            DWRITE_FONT_WEIGHT_NORMAL,
                            false,
                            br.left + (bw - lw) / 2.0,
                            by + 7.0,
                            bw,
                            p.text,
                            1.0,
                        )?;
                        hits.push((br, Action::Back));
                    }
                }
            }
            rt.EndDraw(None, None)?;
        }
        self.hits = hits;
        self.scroll = scroll;
        self.scroll_max = scroll_max;
        // Keep animating only while something moves.
        let moving = matches!(self.page, Page::Splash | Page::Working) || elapsed < FADE_MS;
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
        WM_NCHITTEST => {
            let mut rc = RECT::default();
            // SAFETY: valid out-pointer.
            let _ = unsafe { GetWindowRect(hwnd, &mut rc) };
            let scale = with(|s| s.scale()).unwrap_or(1.0);
            let x = ((lparam.0 & 0xFFFF) as i16 as i32 - rc.left) as f32 / scale;
            let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - rc.top) as f32 / scale;
            let on_control = with(|s| s.hit(x, y).is_some()).unwrap_or(false);
            // Drag by the top strip or the empty sidebar.
            if !on_control && (y < DRAG_H || x < SIDEBAR) {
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
                k if k == VK_RETURN.0 => s.primary(),
                k if k == VK_ESCAPE.0 => s.back(),
                k if k == VK_SPACE.0 => match s.page {
                    Page::Terms => s.act(Action::Accept),
                    Page::Options => s.act(Action::Login),
                    Page::Confirm => s.act(Action::RemoveData),
                    _ => {}
                },
                k if (k == VK_DOWN.0 || k == VK_UP.0) && s.page == Page::Terms => {
                    let d = if k == VK_DOWN.0 { 40.0 } else { -40.0 };
                    s.scroll = (s.scroll + d).clamp(0.0, s.scroll_max);
                    s.redraw();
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
/// `Some(choices)` when the work completed and the user clicked Done,
/// `None` when cancelled or failed.
pub fn run(mode: Mode, defaults: Choices, work: Work) -> Option<Choices> {
    // SAFETY: process-wide DPI mode and COM for WIC, set before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // SAFETY: plain factory creation.
    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
    // SAFETY: plain factory creation.
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
    // SAFETY: in-process COM object on this (STA) thread.
    let wic: Option<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.ok();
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
    // SAFETY: plain monitor queries with valid out-pointers.
    let (x, y, wpx, hpx, mdpi) = unsafe {
        let mon = MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let s = dx as f32 / 96.0;
        let (wpx, hpx) = ((W * s).round() as i32, (H * s).round() as i32);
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
    // A popup has no system title bar or frame: the client area is the whole
    // window, and DWM still rounds its corners and draws its shadow.
    // SAFETY: registered class; the window is destroyed before returning.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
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
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &d as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as _,
            std::mem::size_of_val(&corner) as u32,
        );
        // The backdrop shows through wherever we draw transparent pixels.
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
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(mdpi).max(96);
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
        wic,
        rt: None,
        logo: None,
        dark,
        glass,
        dpi,
        animating: false,
        finished: None,
    };
    STATE.with(|s| *s.borrow_mut() = Some(state));
    with(|s| s.start_anim());
    // SAFETY: our own window, shown once its state is in place.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(hwnd);
    }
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
    fn license_renders_as_plain_text() {
        let t = plain_text("# Title\n\n**Bold** and `code`\n## Sub");
        assert_eq!(t, "Title\n\nBold and code\nSub");
        assert!(plain_text(TERMS).contains("Beta software"));
    }

    #[test]
    fn sidebar_tracks_the_current_step() {
        let (names, i) = steps(true, &Page::Terms);
        assert_eq!(names[i], "License");
        assert_eq!(steps(true, &Page::Failed("x".into())).1, 5);
        let (names, i) = steps(false, &Page::Working);
        assert_eq!(names[i], "Removal");
    }

    #[test]
    fn shortcut_labels_show_the_fallback() {
        assert_eq!(shortcut_label(true, "T"), "Win + Alt + T");
        assert_eq!(shortcut_label(false, "T"), "Ctrl + Win + Alt + T");
    }

    #[test]
    fn easing_is_bounded() {
        assert_eq!(ease(-1.0), 0.0);
        assert_eq!(ease(2.0), 1.0);
        assert!(ease(0.5) > 0.5);
    }
}
