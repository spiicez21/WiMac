//! Drop-down panels anchored under bar icons, styled after Windows 11 Fluent
//! flyouts: 8 DIP rounded corners, hairline border, accent fills, ringed slider
//! thumb, Segoe Fluent Icons. Panels stay compact (see docs/M2_PLAN.md).
//!
//! - **Volume**: one row, mute button, slider, percentage.
//! - **Control Center**: Wi-Fi and Bluetooth tiles, the volume row, and a
//!   footer with battery level and a Settings button.
//!
//! A panel is activated so it can take keyboard input; it closes on Esc or when
//! it loses activation (click elsewhere). One panel is open at a time.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat, IDWriteTextLayout};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UIA_AutomationFocusChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOW, SW_SHOWNORMAL, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::audio::{AppVolume, Audio, AudioDevice};
use crate::bluetooth;
use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::radios::{Radios, Which};
use crate::status;
use crate::theme::Mode;
use crate::wifi::{self, Wifi, WifiList};

/// Thread message: open a panel. `wParam` = [`PanelKind`] as usize,
/// `lParam` = anchor point (screen px), x in the low 16 bits, y in the high 16.
pub const WM_APP_OPEN_PANEL: u32 = WM_APP + 5;
/// Thread message: close the open panel.
pub const WM_APP_CLOSE_PANEL: u32 = WM_APP + 6;
const CLASS_NAME: PCWSTR = w!("WiMacPanel");

/// Panel padding (compact Fluent flyout rhythm).
const PAD: f32 = 12.0;
/// Square icon button size.
const BUTTON: f32 = 32.0;
/// Width reserved for the percentage label at the right of a slider row.
const VALUE_W: f32 = 36.0;
/// Quick-setting tile height.
const TILE_H: f32 = 52.0;
/// Volume-row height inside the Control Center.
const ROW_H: f32 = 44.0;
/// Footer height inside the Control Center.
const FOOTER_H: f32 = 40.0;

const GLYPH_WIFI: char = '\u{E701}';
const GLYPH_BLUETOOTH: char = '\u{E702}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_HOTSPOT: char = '\u{E704}';
const GLYPH_CAST: char = '\u{EC15}';
const GLYPH_CHEVRON: char = '\u{E76C}';
const GLYPH_MIC: char = '\u{E720}';
const GLYPH_MIC_OFF: char = '\u{EC54}';

/// Mixer: device-name label row height.
const LABEL_H: f32 = 26.0;
/// Mixer: slider row height.
const SLIDER_H: f32 = 40.0;
/// Mixer: width of the app-name column.
const APP_NAME_W: f32 = 112.0;
/// Mixer: app icon size.
const APP_ICON: f32 = 16.0;
/// Mixer: most app rows shown.
const MAX_APPS: usize = 6;

/// A slider in the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slider {
    Master,
    Mic,
    App(usize),
}

/// One vertical element of the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MixEntry {
    /// Default device name; `true` = output.
    Device(bool),
    /// "Apps" section label with a divider above.
    AppsHeader,
    Row(Slider),
}

/// Pure: mixer elements and their top y (DIPs).
fn mixer_entries(has_mic: bool, apps: usize) -> Vec<(MixEntry, f32)> {
    // (entry, height, extra gap before it)
    let mut items = vec![
        (MixEntry::Device(true), LABEL_H, 0.0),
        (MixEntry::Row(Slider::Master), SLIDER_H, 0.0),
    ];
    if has_mic {
        items.push((MixEntry::Device(false), LABEL_H, 0.0));
        items.push((MixEntry::Row(Slider::Mic), SLIDER_H, 0.0));
    }
    if apps > 0 {
        items.push((MixEntry::AppsHeader, LABEL_H, 8.0));
        for i in 0..apps.min(MAX_APPS) {
            items.push((MixEntry::Row(Slider::App(i)), SLIDER_H, 0.0));
        }
    }
    let mut y = PAD - 4.0;
    items
        .into_iter()
        .map(|(e, h, gap)| {
            y += gap;
            let top = y;
            y += h;
            (e, top)
        })
        .collect()
}

/// Pure: mixer height for the given content.
fn mixer_height(has_mic: bool, apps: usize) -> f32 {
    let entries = mixer_entries(has_mic, apps);
    let (last, top) = entries
        .last()
        .copied()
        .unwrap_or((MixEntry::AppsHeader, 0.0));
    let h = match last {
        MixEntry::Row(_) => SLIDER_H,
        _ => LABEL_H,
    };
    top + h + PAD - 4.0
}

/// Snapshot of the mixer's devices and apps.
#[derive(Default)]
struct Mixer {
    out_name: String,
    in_name: Option<String>,
    mic: Option<IAudioEndpointVolume>,
    apps: Vec<AppVolume>,
}
const GLYPH_BACK: char = '\u{E72B}';
/// Today panel refresh timer id.
const TODAY_TIMER: usize = 7;
const GLYPH_LOCK: char = '\u{E72E}';
/// Wi-Fi signal glyphs for 1..=4 bars.
const GLYPH_WIFI_BARS: [char; 4] = ['\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'];

/// Sub-page header height.
const HEADER_H: f32 = 48.0;
/// Network row height.
const LIST_ROW_H: f32 = 40.0;
/// Most rows shown at once (keeps the panel compact).
const MAX_ROWS: usize = 7;

/// Which page the Control Center shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Wifi,
    Bluetooth,
    /// Output (`true`) or input device picker.
    Devices(bool),
}

/// Pure: Wi-Fi page height in DIPs for `rows` list entries (min 1 message row).
fn wifi_page_height(rows: usize) -> f32 {
    HEADER_H + LIST_ROW_H * rows.clamp(1, MAX_ROWS) as f32 + 4.0 + FOOTER_H
}

/// Which panel to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    /// Volume slider and mute.
    Volume = 1,
    /// Wi-Fi, Bluetooth, volume, battery, settings.
    Control = 2,
    /// Calendar and system figures (opt-in widgets).
    Today = 3,
}

/// Today panel geometry (DIPs).
const TODAY_W: f32 = 300.0;
const CAL_CELL_H: f32 = 30.0;
const STAT_ROW_H: f32 = 24.0;

/// Pure: Today panel rectangles: (previous month, next month, calendar grid
/// origin and cell width, stats card, notification-centre button), and the
/// panel height.
fn today_layout() -> (Rect, Rect, (f32, f32, f32), Rect, Rect, f32) {
    let w = TODAY_W;
    let header = (PAD, PAD + 30.0);
    let prev = (w - PAD - 64.0, header.0, w - PAD - 34.0, header.1);
    let next = (w - PAD - 30.0, header.0, w - PAD, header.1);
    let cell_w = (w - 2.0 * PAD) / 7.0;
    let grid_top = header.1 + 30.0;
    let grid_bottom = grid_top + 6.0 * CAL_CELL_H;
    let stats = (
        PAD,
        grid_bottom + 10.0,
        w - PAD,
        grid_bottom + 10.0 + 4.0 * STAT_ROW_H + 12.0,
    );
    let button = (PAD, stats.3 + 10.0, w - PAD, stats.3 + 10.0 + 36.0);
    (
        prev,
        next,
        (PAD, grid_top, cell_w),
        stats,
        button,
        button.3 + PAD,
    )
}

impl PanelKind {
    /// Decode a `wParam`.
    pub fn from_wparam(v: usize) -> Option<Self> {
        match v {
            1 => Some(Self::Volume),
            2 => Some(Self::Control),
            3 => Some(Self::Today),
            _ => None,
        }
    }

    /// Size in DIPs.
    pub fn size(self) -> (f32, f32) {
        match self {
            // Initial size; the mixer re-fits itself to its content on open.
            Self::Volume => (340.0, 120.0),
            Self::Control => (340.0, PAD + 2.0 * TILE_H + 8.0 + 8.0 + ROW_H + FOOTER_H),
            Self::Today => (TODAY_W, today_layout().5),
        }
    }

    /// Window title (also the accessible name).
    fn title(self) -> PCWSTR {
        match self {
            Self::Volume => w!("Volume"),
            Self::Control => w!("Control Center"),
            Self::Today => w!("Today"),
        }
    }
}

/// Fluent-style colours for panels.
#[derive(Debug, Clone, Copy)]
struct Colors {
    fill: D2D1_COLOR_F,
    stroke: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    text_secondary: D2D1_COLOR_F,
    text_on_accent: D2D1_COLOR_F,
    track: D2D1_COLOR_F,
    thumb_ring: D2D1_COLOR_F,
    control_fill: D2D1_COLOR_F,
    accent: D2D1_COLOR_F,
}

const fn rgba(hex: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a,
    }
}

/// Pure: readable text colour on an accent fill (WCAG relative luminance).
fn on_accent(accent: D2D1_COLOR_F) -> D2D1_COLOR_F {
    let ch = |v: f32| {
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * ch(accent.r) + 0.7152 * ch(accent.g) + 0.0722 * ch(accent.b);
    // Prefer white (as Windows does) whenever it meets WCAG AA (4.5:1);
    // fall back to black on light accents.
    if 1.05 / (lum + 0.05) >= 4.5 {
        rgba(0xFFFFFF, 1.0)
    } else {
        rgba(0x000000, 0.90)
    }
}

/// `glass`: the frosted backdrop is attached, so the card fill is translucent.
fn colors(mode: Mode, accent: D2D1_COLOR_F, glass: bool) -> Colors {
    let fill_alpha = if glass { 0.80 } else { 1.0 };
    let text_on_accent = on_accent(accent);
    match mode {
        // Windows 11 dark flyout tokens (opaque until the backdrop works).
        Mode::Dark => Colors {
            fill: rgba(0x2C2C2C, fill_alpha),
            stroke: rgba(0xFFFFFF, 0.08),
            text: rgba(0xFFFFFF, 1.0),
            text_secondary: rgba(0xFFFFFF, 0.79),
            text_on_accent,
            track: rgba(0xFFFFFF, 0.54),
            thumb_ring: rgba(0x454545, 1.0),
            control_fill: rgba(0xFFFFFF, 0.06),
            accent,
        },
        Mode::Light => Colors {
            fill: rgba(0xF9F9F9, fill_alpha),
            stroke: rgba(0x000000, 0.06),
            text: rgba(0x000000, 0.90),
            text_secondary: rgba(0x000000, 0.61),
            text_on_accent,
            track: rgba(0x000000, 0.45),
            thumb_ring: rgba(0xFFFFFF, 1.0),
            control_fill: rgba(0xFFFFFF, 0.70),
            accent,
        },
    }
}

/// The Windows accent colour (`HKCU\Software\Microsoft\Windows\DWM\AccentColor`,
/// stored as 0xAABBGGRR). Read only; falls back to Windows' default blue.
/// Use `accent` (config `appearance.accent`) instead of Windows' accent;
/// `"system"` or an invalid value clears the override.
pub fn set_accent(accent: &str) {
    let color = wimac_config::parse_hex_color(accent).map(|(r, g, b)| {
        rgba(
            (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
            1.0,
        )
    });
    ACCENT_OVERRIDE.with(|a| a.set(color));
}

thread_local! {
    /// Accent chosen in WiMac Settings, if any (UI thread only).
    static ACCENT_OVERRIDE: Cell<Option<D2D1_COLOR_F>> = const { Cell::new(None) };
}

pub fn system_accent() -> D2D1_COLOR_F {
    if let Some(c) = ACCENT_OVERRIDE.with(|a| a.get()) {
        return c;
    }
    let mut v: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: valid out-pointers to a u32 and its size; static names; read only.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    }
    .is_ok();
    if !ok {
        return rgba(0x0078D4, 1.0);
    }
    let (r, g, b) = (v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF);
    rgba((r << 16) | (g << 8) | b, 1.0)
}

/// Pure: slider value for a pointer x within a track `[left, right]`.
pub fn slider_value(x: f32, left: f32, right: f32) -> f32 {
    if right <= left {
        return 0.0;
    }
    ((x - left) / (right - left)).clamp(0.0, 1.0)
}

/// Pure: top-left of a panel of `size` anchored under `anchor`, horizontally
/// centred on it and kept inside `[mon_left, mon_right)` with a margin.
pub fn place(
    anchor: (i32, i32),
    size: (i32, i32),
    mon_left: i32,
    mon_right: i32,
    margin: i32,
) -> (i32, i32) {
    let x = anchor.0 - size.0 / 2;
    let max_x = (mon_right - margin - size.0).max(mon_left + margin);
    (x.clamp(mon_left + margin, max_x), anchor.1 + margin)
}

/// A rectangle in DIPs: `(left, top, right, bottom)`.
type Rect = (f32, f32, f32, f32);

/// One row on a list page.
struct ListRow {
    glyph: char,
    lock: bool,
    name: String,
    right: Option<&'static str>,
    highlight: bool,
}

/// A control reachable with Tab.
struct Focusable {
    rect: Rect,
    /// Screen-reader description, e.g. "Volume, 61%".
    label: String,
    /// Arrow keys adjust this slider when focused.
    slider: Option<Slider>,
}

/// Clickable regions in DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    /// Mute button `(left, top, right, bottom)`.
    mute: (f32, f32, f32, f32),
    /// Slider track `(left, right, centre y)`.
    track: (f32, f32, f32),
    /// Wi-Fi and Bluetooth tiles (Control Center only).
    wifi: Option<(f32, f32, f32, f32)>,
    /// Chevron part of the Wi-Fi tile that opens the Wi-Fi page.
    wifi_more: Option<Rect>,
    /// Chevron part of the Bluetooth tile.
    bt_more: Option<Rect>,
    bluetooth: Option<(f32, f32, f32, f32)>,
    /// Settings button (Control Center only).
    settings: Option<(f32, f32, f32, f32)>,
    /// Second tile row: Mobile hotspot and Cast.
    hotspot: Option<Rect>,
    cast: Option<Rect>,
}

/// Pure: layout for a panel kind.
fn layout(kind: PanelKind) -> Layout {
    let (w, _) = kind.size();
    let row = |ty: f32| {
        (
            (PAD, ty - BUTTON / 2.0, PAD + BUTTON, ty + BUTTON / 2.0),
            (PAD + BUTTON + 14.0, w - PAD - VALUE_W - 6.0, ty),
        )
    };
    match kind {
        // No volume controls: park them off the panel.
        PanelKind::Today => Layout {
            mute: (-100.0, -100.0, -99.0, -99.0),
            track: (-100.0, -99.0, -100.0),
            wifi: None,
            wifi_more: None,
            bt_more: None,
            bluetooth: None,
            settings: None,
            hotspot: None,
            cast: None,
        },
        PanelKind::Volume => {
            let (mute, track) = row(kind.size().1 / 2.0);
            Layout {
                mute,
                track,
                wifi: None,
                wifi_more: None,
                bt_more: None,
                bluetooth: None,
                settings: None,
                hotspot: None,
                cast: None,
            }
        }
        PanelKind::Control => {
            let tile_w = (w - 2.0 * PAD - 8.0) / 2.0;
            let (top, bottom) = (PAD, PAD + TILE_H);
            let (top2, bottom2) = (bottom + 8.0, bottom + 8.0 + TILE_H);
            let row_y = bottom2 + 8.0 + ROW_H / 2.0;
            let (mute, track) = row(row_y);
            let footer_y = bottom2 + 8.0 + ROW_H + FOOTER_H / 2.0;
            Layout {
                mute,
                track,
                wifi: Some((PAD, top, PAD + tile_w, bottom)),
                wifi_more: Some((PAD + tile_w - 32.0, top, PAD + tile_w, bottom)),
                bt_more: Some((w - PAD - 32.0, top, w - PAD, bottom)),
                bluetooth: Some((PAD + tile_w + 8.0, top, w - PAD, bottom)),
                settings: Some((w - PAD - 28.0, footer_y - 14.0, w - PAD, footer_y + 14.0)),
                hotspot: Some((PAD, top2, PAD + tile_w, bottom2)),
                cast: Some((PAD + tile_w + 8.0, top2, w - PAD, bottom2)),
            }
        }
    }
}

fn contains(r: (f32, f32, f32, f32), x: f32, y: f32) -> bool {
    x >= r.0 && x < r.2 && y >= r.1 && y < r.3
}

/// What a click did.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Action {
    None,
    Redraw,
    Close,
}

/// State reachable from the panel's window procedure.
struct PanelData {
    kind: PanelKind,
    gfx: Rc<Gfx>,
    hwnd: HWND,
    visual: IDCompositionVisual2,
    surface: RefCell<IDCompositionSurface>,
    page: Cell<Page>,
    wifi: Rc<Wifi>,
    wifi_list: RefCell<WifiList>,
    audio: Rc<Audio>,
    mixer: RefCell<Mixer>,
    drag: Cell<Option<Slider>>,
    devices: RefCell<Vec<AudioDevice>>,
    icons: Rc<Icons>,
    /// Icon bitmaps by executable path, loaded once per panel.
    icon_cache: RefCell<std::collections::HashMap<String, Option<IWICBitmapSource>>>,
    dpi: u32,
    colors: Colors,
    endpoint: Option<IAudioEndpointVolume>,
    radios: Rc<Radios>,
    dragging: Cell<bool>,
    owner_thread: u32,
    /// Keyboard focus index into `focusables()`; `None` until the keyboard is used.
    focus: Cell<Option<usize>>,
    /// Accessible name (panel + focused control), read by the UIA provider.
    name: std::sync::Arc<std::sync::Mutex<String>>,
    provider: IRawElementProviderSimple,
    /// Today panel: months away from the current one, and the latest figures.
    month_offset: Cell<i32>,
    stats: Cell<crate::today::Stats>,
}

impl PanelData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn volume(&self) -> (f32, bool) {
        self.endpoint
            .as_ref()
            .and_then(|ep| {
                // SAFETY: valid endpoint interface.
                unsafe {
                    Some((
                        ep.GetMasterVolumeLevelScalar().ok()?,
                        ep.GetMute().ok()?.as_bool(),
                    ))
                }
            })
            .unwrap_or((0.0, true))
    }

    fn set_volume(&self, v: f32) {
        if let Some(ep) = &self.endpoint {
            // SAFETY: valid endpoint; value clamped to the documented 0..=1 range.
            unsafe {
                let _ = ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null());
                if v > 0.0 {
                    let _ = ep.SetMute(false, std::ptr::null());
                }
            }
        }
    }

    fn toggle_mute(&self) {
        let (_, muted) = self.volume();
        if let Some(ep) = &self.endpoint {
            // SAFETY: valid endpoint.
            let _ = unsafe { ep.SetMute(!muted, std::ptr::null()) };
        }
    }

    fn draw(&self) -> Result<()> {
        match self.page.get() {
            Page::Main if self.kind == PanelKind::Volume => self.draw_mixer(),
            Page::Main if self.kind == PanelKind::Today => self.draw_today(),
            Page::Main => self.draw_main(),
            Page::Wifi | Page::Bluetooth | Page::Devices(_) => self.draw_list(),
        }
    }

    /// Size in DIPs for the current page.
    fn size(&self) -> (f32, f32) {
        match self.page.get() {
            Page::Main if self.kind == PanelKind::Volume => {
                let m = self.mixer.borrow();
                (
                    self.kind.size().0,
                    mixer_height(m.mic.is_some(), m.apps.len()),
                )
            }
            Page::Main => self.kind.size(),
            Page::Wifi | Page::Bluetooth | Page::Devices(_) => {
                (self.kind.size().0, wifi_page_height(self.list_len()))
            }
        }
    }

    /// Switch page, resizing the window and its surface to fit.
    fn show_page(&self, page: Page) {
        self.page.set(page);
        if self.focus.get().is_some() {
            // Keyboard mode: start the new page at its first control.
            self.focus.set(Some(0));
        }
        if page == Page::Bluetooth {
            self.radios.refresh();
        }
        if let Page::Devices(output) = page {
            *self.devices.borrow_mut() = self.audio.devices(output);
        }
        if page == Page::Main && self.kind == PanelKind::Volume {
            self.load_mixer();
        }
        if page == Page::Wifi {
            self.wifi.scan();
            *self.wifi_list.borrow_mut() = self.wifi.list();
        }
        let s = self.scale();
        let (w, h) = self.size();
        let (pw, ph) = ((w * s).round() as i32, (h * s).round() as i32);
        // SAFETY: our own window and composition objects; size is non-zero.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                pw,
                ph,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(surface) = self.gfx.dcomp.CreateSurface(
                pw as u32,
                ph as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            ) && self.visual.SetContent(&surface).is_ok()
            {
                *self.surface.borrow_mut() = surface;
            }
        }
        let _ = self.draw();
    }

    fn draw_main(&self) -> Result<()> {
        let c = &self.colors;
        let g = &self.gfx;
        let s = self.scale();
        let (w, h) = self.kind.size();
        let l = layout(self.kind);
        let (level, muted) = self.volume();
        let radios = self.radios.snapshot();

        let text = |t: &str| g.layout(t, &g.regular);
        let icon = |ch: char| g.layout(&ch.to_string(), &g.icons);
        let (pct_l, pct_w, pct_h) = text(&format!("{}%", (level * 100.0).round() as u32))?;
        let (vol_l, vol_w, vol_h) = icon(status::volume_glyph(level, muted))?;
        let (tl, tr, ty) = l.track;
        let thumb_x = tl + (tr - tl) * if muted { 0.0 } else { level };

        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.borrow().BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let b = |col: &D2D1_COLOR_F| dc.CreateSolidColorBrush(col, None);
            let rr = |r: (f32, f32, f32, f32), rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: r.0,
                    top: r.1,
                    right: r.2,
                    bottom: r.3,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let draw = |layout: &IDWriteTextLayout, x: f32, y: f32, br: &ID2D1SolidColorBrush| {
                dc.DrawTextLayout(at(x, y), layout, br, D2D1_DRAW_TEXT_OPTIONS_NONE);
            };
            let (text_b, sec_b, stroke_b) = (b(&c.text)?, b(&c.text_secondary)?, b(&c.stroke)?);

            // Card: fill + 1 px stroke, 8 DIP radius (DWM also rounds the window).
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr((0.0, 0.0, w, h), 8.0), &b(&c.fill)?);
            dc.DrawRoundedRectangle(
                &rr((half, half, w - half, h - half), 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            // Quick-setting tiles: accent when on, subtle when off.
            let tiles = [
                (
                    l.wifi,
                    GLYPH_WIFI,
                    "Wi-Fi",
                    radios.wifi,
                    radios.network_name.clone(),
                ),
                (
                    l.bluetooth,
                    GLYPH_BLUETOOTH,
                    "Bluetooth",
                    radios.bluetooth,
                    None,
                ),
                (l.hotspot, GLYPH_HOTSPOT, "Hotspot", radios.hotspot, None),
                // Cast is an action, never "on".
                (l.cast, GLYPH_CAST, "Cast", Some(false), None),
            ];
            for (rect, glyph, name, state, detail) in tiles {
                let Some(r) = rect else { continue };
                let on = state == Some(true);
                let (fill, fg, fg2) = if on {
                    (b(&c.accent)?, b(&c.text_on_accent)?, b(&c.text_on_accent)?)
                } else {
                    (b(&c.control_fill)?, text_b.clone(), sec_b.clone())
                };
                dc.FillRoundedRectangle(&rr(r, 6.0), &fill);
                if !on {
                    dc.DrawRoundedRectangle(&rr(r, 6.0), &stroke_b, 1.0 / s, None);
                }
                let (gl, gw, gh) = icon(glyph)?;
                draw(
                    &gl,
                    r.0 + 12.0 + (16.0 - gw) / 2.0,
                    (r.1 + r.3) / 2.0 - gh / 2.0,
                    &fg,
                );
                let sub = match state {
                    _ if glyph == GLYPH_CAST => "Wireless display".to_string(),
                    None => "Unavailable".to_string(),
                    Some(false) => "Off".to_string(),
                    Some(true) => detail.unwrap_or_else(|| "On".to_string()),
                };
                let (nl, _, nh) = g.layout(name, &g.label)?;
                let (sl, _, sh) = text(&sub)?;
                let mid = (r.1 + r.3) / 2.0;
                draw(&nl, r.0 + 40.0, mid - nh + 1.0, &fg);
                // Clip long network names to the tile.
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: r.0 + 40.0,
                        top: r.1,
                        // Leave room for the chevron only on split tiles.
                        right: r.2
                            - if matches!(glyph, GLYPH_WIFI | GLYPH_BLUETOOTH) {
                                36.0
                            } else {
                                8.0
                            },
                        bottom: r.3,
                    },
                    Default::default(),
                );
                draw(&sl, r.0 + 40.0, mid + sh * 0.0 - 1.0, &fg2);
                dc.PopAxisAlignedClip();
                let more = match glyph {
                    GLYPH_WIFI => l.wifi_more,
                    GLYPH_BLUETOOTH => l.bt_more,
                    _ => None,
                };
                if let Some(m) = more {
                    // Split tile: soft hairline divider, then a chevron to the sub-page.
                    fg2.SetOpacity(0.35);
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: m.0,
                            top: m.1 + 14.0,
                            right: m.0 + 1.0 / s,
                            bottom: m.3 - 14.0,
                        },
                        &fg2,
                    );
                    fg2.SetOpacity(1.0);
                    let (cl, cw, ch) = icon(GLYPH_CHEVRON)?;
                    draw(&cl, (m.0 + m.2) / 2.0 - cw / 2.0, mid - ch / 2.0, &fg);
                }
            }

            // Volume row: [mute button] [slider] [percentage].
            dc.FillRoundedRectangle(&rr(l.mute, 4.0), &b(&c.control_fill)?);
            let (mx, my) = ((l.mute.0 + l.mute.2) / 2.0, (l.mute.1 + l.mute.3) / 2.0);
            draw(&vol_l, mx - vol_w / 2.0, my - vol_h / 2.0, &text_b);
            draw(&pct_l, w - PAD - pct_w, ty - pct_h / 2.0, &sec_b);
            dc.FillRoundedRectangle(&rr((tl, ty - 2.0, tr, ty + 2.0), 2.0), &b(&c.track)?);
            dc.FillRoundedRectangle(&rr((tl, ty - 2.0, thumb_x, ty + 2.0), 2.0), &b(&c.accent)?);
            let circle = |r: f32| D2D1_ELLIPSE {
                point: at(thumb_x, ty),
                radiusX: r,
                radiusY: r,
            };
            dc.FillEllipse(&circle(10.0), &b(&c.thumb_ring)?);
            dc.DrawEllipse(&circle(10.0), &stroke_b, 1.0 / s, None);
            let dot = if self.dragging.get() { 5.0 } else { 6.0 };
            dc.FillEllipse(&circle(dot), &b(&c.accent)?);

            // Footer: divider, battery, settings.
            if let Some(set) = l.settings {
                let top = h - FOOTER_H;
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top,
                        right: w,
                        bottom: top + 1.0 / s,
                    },
                    &stroke_b,
                );
                let fy = (set.1 + set.3) / 2.0;
                if let Some((pct, charging)) = status::read_battery() {
                    let (bl, _, bh) = icon(status::battery_glyph(pct, charging))?;
                    draw(&bl, PAD, fy - bh / 2.0, &text_b);
                    let (tl2, _, th2) = text(&format!("{pct}%"))?;
                    draw(&tl2, PAD + 24.0, fy - th2 / 2.0, &text_b);
                }
                let (sl, sw, sh) = icon(GLYPH_SETTINGS)?;
                draw(
                    &sl,
                    (set.0 + set.2) / 2.0 - sw / 2.0,
                    fy - sh / 2.0,
                    &text_b,
                );
            }
            self.draw_focus(&dc)?;
            self.surface.borrow().EndDraw()?;
        }
        self.gfx.commit()
    }

    /// Handle pointer input in DIPs.
    fn pointer(&self, msg: u32, x: f32, y: f32) -> Action {
        if self.page.get() != Page::Main {
            return self.pointer_list(msg, x, y);
        }
        if self.kind == PanelKind::Volume {
            return self.pointer_mixer(msg, x, y);
        }
        if self.kind == PanelKind::Today {
            return self.pointer_today(msg, x, y);
        }
        let l = layout(self.kind);
        let (tl, tr, ty) = l.track;
        match msg {
            WM_LBUTTONDOWN if contains(l.mute, x, y) => {
                self.toggle_mute();
                Action::Redraw
            }
            WM_LBUTTONDOWN if (y - ty).abs() <= 14.0 && (tl - 10.0..=tr + 10.0).contains(&x) => {
                self.dragging.set(true);
                self.set_volume(slider_value(x, tl, tr));
                Action::Redraw
            }
            WM_LBUTTONDOWN if l.wifi_more.is_some_and(|r| contains(r, x, y)) => {
                self.show_page(Page::Wifi);
                Action::None
            }
            WM_LBUTTONDOWN if l.wifi.is_some_and(|r| contains(r, x, y)) => {
                self.radios.toggle(Which::Wifi);
                Action::None // redrawn when the worker reports the new state
            }
            WM_LBUTTONDOWN if l.bt_more.is_some_and(|r| contains(r, x, y)) => {
                self.show_page(Page::Bluetooth);
                Action::None
            }
            WM_LBUTTONDOWN if l.bluetooth.is_some_and(|r| contains(r, x, y)) => {
                self.radios.toggle(Which::Bluetooth);
                Action::None
            }
            WM_LBUTTONDOWN if l.hotspot.is_some_and(|r| contains(r, x, y)) => {
                self.radios.toggle(Which::Hotspot);
                Action::None
            }
            WM_LBUTTONDOWN if l.cast.is_some_and(|r| contains(r, x, y)) => {
                open_uri(w!("ms-settings-connectabledevices:devicediscovery"));
                Action::Close
            }
            WM_LBUTTONDOWN if l.settings.is_some_and(|r| contains(r, x, y)) => {
                open_uri(w!("ms-settings:"));
                Action::Close
            }
            WM_MOUSEMOVE if self.dragging.get() => {
                self.set_volume(slider_value(x, tl, tr));
                Action::Redraw
            }
            WM_LBUTTONUP if self.dragging.get() => {
                self.dragging.set(false);
                Action::Redraw
            }
            _ => Action::None,
        }
    }

    /// Rows for the current list page, or a single message to show instead.
    fn list_items(&self) -> std::result::Result<Vec<ListRow>, &'static str> {
        let radios = self.radios.snapshot();
        match self.page.get() {
            Page::Wifi => {
                if radios.wifi != Some(true) {
                    return Err("Wi-Fi is off");
                }
                match &*self.wifi_list.borrow() {
                    WifiList::NoAdapter => Err("No Wi-Fi adapter"),
                    WifiList::LocationDenied => Err("Allow location access to see networks"),
                    WifiList::Networks(n) if n.is_empty() => Err("Searching for networks…"),
                    WifiList::Networks(n) => Ok(n
                        .iter()
                        .map(|n| ListRow {
                            glyph: GLYPH_WIFI_BARS[wifi::bars(n.signal) - 1],
                            lock: n.secured,
                            name: n.ssid.clone(),
                            right: n.connected.then_some("Connected"),
                            highlight: n.connected,
                        })
                        .collect()),
                }
            }
            Page::Bluetooth => match radios.bluetooth {
                None => Err("No Bluetooth adapter"),
                Some(false) => Err("Bluetooth is off"),
                Some(true) if radios.bluetooth_devices.is_empty() => Err("No paired devices"),
                Some(true) => Ok(radios
                    .bluetooth_devices
                    .iter()
                    .map(|d| ListRow {
                        glyph: bluetooth::glyph(d.kind),
                        lock: false,
                        name: d.name.clone(),
                        right: d.connected.then_some("Connected"),
                        highlight: d.connected,
                    })
                    .collect()),
            },
            Page::Devices(output) => {
                let devices = self.devices.borrow();
                if devices.is_empty() {
                    return Err("No devices found");
                }
                Ok(devices
                    .iter()
                    .map(|d| ListRow {
                        glyph: if output {
                            status::volume_glyph(1.0, false)
                        } else {
                            GLYPH_MIC
                        },
                        lock: false,
                        name: d.name.clone(),
                        right: d.is_default.then_some("In use"),
                        highlight: d.is_default,
                    })
                    .collect())
            }
            Page::Main => Ok(Vec::new()),
        }
    }

    /// Number of list rows the page needs (a message takes one).
    fn list_len(&self) -> usize {
        self.list_items().map(|v| v.len()).unwrap_or(1)
    }

    /// List page row rectangles in DIPs.
    fn list_rows(&self) -> Vec<Rect> {
        let (w, _) = self.size();
        (0..self.list_len().clamp(1, MAX_ROWS))
            .map(|i| {
                let top = HEADER_H + LIST_ROW_H * i as f32;
                (4.0, top, w - 4.0, top + LIST_ROW_H)
            })
            .collect()
    }

    /// Header controls: back button and the on/off switch.
    fn list_header(&self) -> (Rect, Rect) {
        let (w, _) = self.size();
        let y = HEADER_H / 2.0;
        (
            (PAD - 4.0, y - 16.0, PAD + 28.0, y + 16.0),
            (w - PAD - 40.0, y - 10.0, w - PAD, y + 10.0),
        )
    }

    /// Title, switch state (`None` = no switch) and footer link text.
    fn list_meta(&self) -> (&'static str, Option<bool>, &'static str) {
        let r = self.radios.snapshot();
        match self.page.get() {
            Page::Bluetooth => (
                "Bluetooth",
                Some(r.bluetooth == Some(true)),
                "More Bluetooth settings",
            ),
            Page::Devices(true) => ("Output", None, "More sound settings"),
            Page::Devices(false) => ("Input", None, "More sound settings"),
            _ => ("Wi-Fi", Some(r.wifi == Some(true)), "More Wi-Fi settings"),
        }
    }

    fn draw_list(&self) -> Result<()> {
        let c = &self.colors;
        let g = &self.gfx;
        let s = self.scale();
        let (w, h) = self.size();
        let (title, switch_state, footer) = self.list_meta();
        let on = switch_state == Some(true);
        let items = self.list_items();
        let (back, switch) = self.list_header();
        let rows = self.list_rows();
        let text = |t: &str| g.layout(t, &g.regular);
        let icon = |ch: char| g.layout(&ch.to_string(), &g.icons);

        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.borrow().BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let b = |col: &D2D1_COLOR_F| dc.CreateSolidColorBrush(col, None);
            let rr = |r: Rect, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: r.0,
                    top: r.1,
                    right: r.2,
                    bottom: r.3,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let draw = |layout: &IDWriteTextLayout, x: f32, y: f32, br: &ID2D1SolidColorBrush| {
                dc.DrawTextLayout(at(x, y), layout, br, D2D1_DRAW_TEXT_OPTIONS_NONE);
            };
            let (text_b, sec_b, stroke_b) = (b(&c.text)?, b(&c.text_secondary)?, b(&c.stroke)?);
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr((0.0, 0.0, w, h), 8.0), &b(&c.fill)?);
            dc.DrawRoundedRectangle(
                &rr((half, half, w - half, h - half), 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            // Header: back, title, Fluent toggle switch.
            let hy = HEADER_H / 2.0;
            let (bl, bw, bh) = icon(GLYPH_BACK)?;
            draw(
                &bl,
                (back.0 + back.2) / 2.0 - bw / 2.0,
                hy - bh / 2.0,
                &text_b,
            );
            let (tl, _, th) = g.layout(title, &g.label)?;
            draw(&tl, back.2 + 8.0, hy - th / 2.0, &text_b);
            let knob_x = if on { switch.2 - 10.0 } else { switch.0 + 10.0 };
            if switch_state.is_none() {
                // Device pages have no on/off switch.
            } else if on {
                dc.FillRoundedRectangle(&rr(switch, 10.0), &b(&c.accent)?);
            } else {
                dc.DrawRoundedRectangle(&rr(switch, 10.0), &sec_b, 1.0, None);
            }
            let knob = D2D1_ELLIPSE {
                point: at(knob_x, hy),
                radiusX: 6.0,
                radiusY: 6.0,
            };
            let knob_b = if on {
                b(&c.text_on_accent)?
            } else {
                sec_b.clone()
            };
            if switch_state.is_some() {
                dc.FillEllipse(&knob, &knob_b);
            }
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: HEADER_H - 1.0 / s,
                    right: w,
                    bottom: HEADER_H,
                },
                &stroke_b,
            );

            match &items {
                Err(m) => {
                    let (ml, _, mh) = text(m)?;
                    draw(&ml, PAD, rows[0].1 + LIST_ROW_H / 2.0 - mh / 2.0, &sec_b);
                }
                Ok(list) => {
                    for (it, r) in list.iter().zip(rows.iter()) {
                        let mid = (r.1 + r.3) / 2.0;
                        if it.highlight {
                            dc.FillRoundedRectangle(&rr(*r, 4.0), &b(&c.control_fill)?);
                        }
                        let (gl, gw, gh) = icon(it.glyph)?;
                        draw(&gl, PAD + (16.0 - gw) / 2.0, mid - gh / 2.0, &text_b);
                        let mut x = PAD + 28.0;
                        if it.lock {
                            let (ll, _, lh) = icon(GLYPH_LOCK)?;
                            draw(&ll, x, mid - lh / 2.0, &sec_b);
                            x += 18.0;
                        }
                        dc.PushAxisAlignedClip(
                            &D2D_RECT_F {
                                left: x,
                                top: r.1,
                                right: w - PAD - 76.0,
                                bottom: r.3,
                            },
                            Default::default(),
                        );
                        let (nl, _, nh) = text(&it.name)?;
                        draw(&nl, x, mid - nh / 2.0, &text_b);
                        dc.PopAxisAlignedClip();
                        if let Some(right) = it.right {
                            let (cl, cw, ch) = text(right)?;
                            draw(&cl, w - PAD - cw, mid - ch / 2.0, &sec_b);
                        }
                    }
                }
            }

            // Footer link (secondary text: user accents can be too dim to read).
            let top = h - FOOTER_H;
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top,
                    right: w,
                    bottom: top + 1.0 / s,
                },
                &stroke_b,
            );
            let (fl, _, fh) = text(footer)?;
            draw(&fl, PAD, top + FOOTER_H / 2.0 - fh / 2.0, &sec_b);
            self.draw_focus(&dc)?;
            self.surface.borrow().EndDraw()?;
        }
        self.gfx.commit()
    }

    fn pointer_list(&self, msg: u32, x: f32, y: f32) -> Action {
        if msg != WM_LBUTTONDOWN {
            return Action::None;
        }
        let page = self.page.get();
        let (_, h) = self.size();
        let (back, switch) = self.list_header();
        if contains(back, x, y) {
            self.show_page(Page::Main);
            return Action::None;
        }
        let switch_hit = (
            switch.0 - 6.0,
            switch.1 - 8.0,
            switch.2 + 6.0,
            switch.3 + 8.0,
        );
        if self.list_meta().1.is_some() && contains(switch_hit, x, y) {
            self.radios.toggle(if page == Page::Bluetooth {
                Which::Bluetooth
            } else {
                Which::Wifi
            });
            return Action::None;
        }
        if y >= h - FOOTER_H {
            open_uri(match page {
                Page::Bluetooth => w!("ms-settings:bluetooth"),
                Page::Devices(_) => w!("ms-settings:sound"),
                _ => w!("ms-settings:network-wifi"),
            });
            return Action::Close;
        }
        let Some(row) = self.list_rows().iter().position(|r| contains(*r, x, y)) else {
            return Action::None;
        };
        if let Page::Devices(_) = page {
            let id = self.devices.borrow().get(row).map(|d| d.id.clone());
            if let Some(id) = id {
                if let Err(e) = crate::policy::set_default_device(&id) {
                    // Undocumented API failed (ADR-011): fall back to Windows.
                    eprintln!("wimac-bar: could not switch device ({e}); opening Sound settings");
                    open_uri(w!("ms-settings:sound"));
                    return Action::Close;
                }
                // Back to the mixer, now showing the new device.
                self.show_page(Page::Main);
            }
            return Action::None;
        }
        if page == Page::Bluetooth {
            // Connecting audio/input devices is handled by Windows.
            if self.list_items().is_ok() {
                open_uri(w!("ms-settings:bluetooth"));
                return Action::Close;
            }
            return Action::None;
        }
        let list = self.wifi_list.borrow().clone();
        match list {
            WifiList::LocationDenied if row == 0 => {
                open_uri(w!("ms-settings:privacy-location"));
                Action::Close
            }
            WifiList::Networks(nets) if row < nets.len() => {
                let n = &nets[row];
                if n.connected {
                    self.wifi.disconnect();
                    Action::None
                } else if let Some(p) = &n.profile
                    && self.wifi.connect(p)
                {
                    Action::None
                } else {
                    // New network: let Windows ask for the password.
                    open_uri(w!("ms-availablenetworks:"));
                    Action::Close
                }
            }
            _ => Action::None,
        }
    }

    /// Cached icon for an executable at this panel's DPI.
    fn app_icon(&self, path: &str) -> Option<IWICBitmapSource> {
        if let Some(hit) = self.icon_cache.borrow().get(path) {
            return hit.clone();
        }
        let px = (APP_ICON * self.scale()).round() as u32;
        let loaded = self.icons.load(path, px);
        self.icon_cache
            .borrow_mut()
            .insert(path.to_string(), loaded.clone());
        loaded
    }

    /// Reload device names, microphone and app sessions (on open).
    fn load_mixer(&self) {
        let a = &self.audio;
        *self.mixer.borrow_mut() = Mixer {
            out_name: a
                .device_name(true)
                .unwrap_or_else(|| "No output device".into()),
            in_name: a.device_name(false),
            mic: a.microphone(),
            apps: a.apps(),
        };
    }

    /// Mixer entries with their top y in DIPs.
    fn mixer_entries(&self) -> Vec<(MixEntry, f32)> {
        let m = self.mixer.borrow();
        mixer_entries(m.mic.is_some(), m.apps.len())
    }

    fn slider_value(&self, which: Slider) -> (f32, bool) {
        let m = self.mixer.borrow();
        let ep = |e: Option<&IAudioEndpointVolume>| {
            e.and_then(|ep| {
                // SAFETY: valid endpoint interface.
                unsafe {
                    Some((
                        ep.GetMasterVolumeLevelScalar().ok()?,
                        ep.GetMute().ok()?.as_bool(),
                    ))
                }
            })
            .unwrap_or((0.0, true))
        };
        match which {
            Slider::Master => ep(self.endpoint.as_ref()),
            Slider::Mic => ep(m.mic.as_ref()),
            Slider::App(i) => m
                .apps
                .get(i)
                .map(|a| (a.volume, a.muted))
                .unwrap_or((0.0, true)),
        }
    }

    fn set_slider(&self, which: Slider, v: f32) {
        let v = v.clamp(0.0, 1.0);
        match which {
            Slider::Master => self.set_volume(v),
            Slider::Mic => {
                if let Some(ep) = &self.mixer.borrow().mic {
                    // SAFETY: valid endpoint; value clamped.
                    unsafe {
                        let _ = ep.SetMasterVolumeLevelScalar(v, std::ptr::null());
                        if v > 0.0 {
                            let _ = ep.SetMute(false, std::ptr::null());
                        }
                    }
                }
            }
            Slider::App(i) => {
                let mut m = self.mixer.borrow_mut();
                if let Some(a) = m.apps.get_mut(i) {
                    a.set_volume(v);
                    a.reload();
                }
            }
        }
    }

    fn toggle_slider_mute(&self, which: Slider) {
        match which {
            Slider::Master => self.toggle_mute(),
            Slider::Mic => {
                let (_, muted) = self.slider_value(Slider::Mic);
                if let Some(ep) = &self.mixer.borrow().mic {
                    // SAFETY: valid endpoint.
                    let _ = unsafe { ep.SetMute(!muted, std::ptr::null()) };
                }
            }
            Slider::App(i) => {
                let mut m = self.mixer.borrow_mut();
                if let Some(a) = m.apps.get_mut(i) {
                    a.toggle_mute();
                    a.reload();
                }
            }
        }
    }

    /// Track `(left, right)` for a slider row: buttons for devices, a name for apps.
    fn track_for(&self, which: Slider) -> (f32, f32) {
        let (w, _) = self.size();
        let lead = match which {
            Slider::App(_) => PAD + APP_NAME_W + 10.0,
            _ => PAD + BUTTON + 14.0,
        };
        (lead, w - PAD - VALUE_W - 6.0)
    }

    fn pointer_today(&self, msg: u32, x: f32, y: f32) -> Action {
        if msg != WM_LBUTTONDOWN {
            return Action::None;
        }
        let (prev, next, _, _, button, _) = today_layout();
        if contains(prev, x, y) {
            self.month_offset.set(self.month_offset.get() - 1);
            Action::Redraw
        } else if contains(next, x, y) {
            self.month_offset.set(self.month_offset.get() + 1);
            Action::Redraw
        } else if contains(button, x, y) {
            // SAFETY: static URI; no owner window needed.
            let _ = unsafe {
                windows::Win32::UI::Shell::ShellExecuteW(
                    None,
                    w!("open"),
                    w!("ms-actioncenter:"),
                    None,
                    None,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                )
            };
            Action::Close
        } else {
            Action::None
        }
    }

    fn draw_today(&self) -> Result<()> {
        let c = &self.colors;
        let g = &self.gfx;
        let s = self.scale();
        let (w, h) = self.kind.size();
        let (prev, next, (gx, gy, cell_w), stats_r, button, _) = today_layout();
        let (ty, tm, td) = crate::today::today();
        let (y, m) = crate::today::add_months(ty, tm, self.month_offset.get());
        let grid = crate::today::month_grid(y, m);
        let st = self.stats.get();
        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.borrow().BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let b = |col: &D2D1_COLOR_F| dc.CreateSolidColorBrush(col, None);
            let rr = |r: Rect, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: r.0,
                    top: r.1,
                    right: r.2,
                    bottom: r.3,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let (text_b, sec_b, stroke_b) = (b(&c.text)?, b(&c.text_secondary)?, b(&c.stroke)?);
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr((0.0, 0.0, w, h), 8.0), &b(&c.fill)?);
            dc.DrawRoundedRectangle(
                &rr((half, half, w - half, h - half), 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );
            // Text centred in a rect.
            let centre = |t: &str,
                          r: Rect,
                          fmt: &IDWriteTextFormat,
                          br: &ID2D1SolidColorBrush|
             -> Result<()> {
                let (l, lw, lh) = g.layout(t, fmt)?;
                dc.DrawTextLayout(
                    at((r.0 + r.2 - lw) / 2.0, (r.1 + r.3 - lh) / 2.0),
                    &l,
                    br,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                Ok(())
            };

            // Header: "December 2026" and month arrows.
            let (hl, _, hh) = g.layout(
                &format!("{} {y}", crate::today::MONTHS[(m - 1) as usize]),
                &g.label,
            )?;
            dc.DrawTextLayout(
                at(PAD + 4.0, (prev.1 + prev.3 - hh) / 2.0),
                &hl,
                &text_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let control_fill = b(&c.control_fill)?;
            for (r, glyph) in [(prev, '\u{E76B}'), (next, GLYPH_CHEVRON)] {
                dc.FillRoundedRectangle(&rr(r, 4.0), &control_fill);
                centre(&glyph.to_string(), r, &g.icons, &sec_b)?;
            }

            // Weekday header and the month grid; today in an accent circle.
            for (i, wd) in crate::today::WEEKDAYS.iter().enumerate() {
                let x = gx + i as f32 * cell_w;
                centre(wd, (x, gy - 26.0, x + cell_w, gy - 4.0), &g.regular, &sec_b)?;
            }
            let is_this_month = (y, m) == (ty, tm);
            let accent_b = b(&c.accent)?;
            let on_accent = b(&c.text_on_accent)?;
            for (i, day) in grid.iter().enumerate() {
                let Some(day) = day else { continue };
                let (col, row) = ((i % 7) as f32, (i / 7) as f32);
                let r = (
                    gx + col * cell_w,
                    gy + row * CAL_CELL_H,
                    gx + (col + 1.0) * cell_w,
                    gy + (row + 1.0) * CAL_CELL_H,
                );
                let today = is_this_month && *day == td;
                if today {
                    let (cx, cy) = ((r.0 + r.2) / 2.0, (r.1 + r.3) / 2.0);
                    dc.FillEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: at(cx, cy),
                            radiusX: 13.0,
                            radiusY: 13.0,
                        },
                        &accent_b,
                    );
                }
                let weekend = i % 7 >= 5;
                let br = if today {
                    &on_accent
                } else if weekend {
                    &sec_b
                } else {
                    &text_b
                };
                centre(&day.to_string(), r, &g.regular, br)?;
            }

            // System figures.
            dc.FillRoundedRectangle(&rr(stats_r, 6.0), &control_fill);
            let pct = |v: f32| format!("{}%", (v * 100.0).round() as u32);
            // (label, value, meter fill, level input: usage, battery inverted).
            let cpu = st.cpu.unwrap_or(0.0);
            let mem = st.memory as f32 / 100.0;
            let rows = [
                (
                    "CPU",
                    st.cpu.map(pct).unwrap_or_else(|| "…".into()),
                    cpu,
                    cpu,
                ),
                ("Memory", format!("{}%", st.memory), mem, mem),
                (
                    "Battery",
                    st.battery
                        .map(|(p, ch)| format!("{p}%{}", if ch { " · charging" } else { "" }))
                        .unwrap_or_else(|| "No battery".into()),
                    st.battery.map(|(p, _)| f32::from(p) / 100.0).unwrap_or(0.0),
                    st.battery
                        .map(|(p, ch)| if ch { 0.0 } else { 1.0 - f32::from(p) / 100.0 })
                        .unwrap_or(0.0),
                ),
                ("Up time", crate::today::format_uptime(st.uptime), -1.0, 0.0),
            ];
            let track = b(&c.stroke)?;
            // Green / amber / red, readable in both themes.
            let (ok_b, busy_b, high_b) = (
                b(&rgba(0x3FB950, 1.0))?,
                b(&rgba(0xE3A008, 1.0))?,
                b(&rgba(0xF0524F, 1.0))?,
            );
            for (i, (label, value, frac, usage)) in rows.iter().enumerate() {
                let ry = stats_r.1 + 6.0 + i as f32 * STAT_ROW_H;
                let (ll, _, lh) = g.layout(label, &g.regular)?;
                dc.DrawTextLayout(
                    at(stats_r.0 + 12.0, ry + (STAT_ROW_H - lh) / 2.0),
                    &ll,
                    &sec_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                let (vl, vw, vh) = g.layout(value, &g.regular)?;
                dc.DrawTextLayout(
                    at(stats_r.2 - 12.0 - vw, ry + (STAT_ROW_H - vh) / 2.0),
                    &vl,
                    &text_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                // A thin meter between label and value.
                if *frac >= 0.0 {
                    let (bx0, bx1) = (stats_r.0 + 84.0, stats_r.0 + 160.0);
                    let by = ry + STAT_ROW_H / 2.0 - 2.0;
                    dc.FillRoundedRectangle(&rr((bx0, by, bx1, by + 4.0), 2.0), &track);
                    let fill = match crate::today::level(*usage) {
                        crate::today::Level::Ok => &ok_b,
                        crate::today::Level::Busy => &busy_b,
                        crate::today::Level::High => &high_b,
                    };
                    dc.FillRoundedRectangle(
                        &rr(
                            (bx0, by, bx0 + (bx1 - bx0) * frac.clamp(0.0, 1.0), by + 4.0),
                            2.0,
                        ),
                        fill,
                    );
                }
            }

            // Notification centre.
            dc.FillRoundedRectangle(&rr(button, 6.0), &control_fill);
            centre("Notification center", button, &g.regular, &text_b)?;
            self.draw_focus(&dc)?;
            self.surface.borrow().EndDraw()?;
        }
        self.gfx.commit()
    }

    fn draw_mixer(&self) -> Result<()> {
        let c = &self.colors;
        let g = &self.gfx;
        let s = self.scale();
        let (w, h) = self.size();
        let entries = self.mixer_entries();
        let text = |t: &str| g.layout(t, &g.regular);
        let icon = |ch: char| g.layout(&ch.to_string(), &g.icons);

        let mut offset = POINT::default();
        // SAFETY: paired BeginDraw/EndDraw; the context is used only in between.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.borrow().BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / s,
                offset.y as f32 / s,
            ));
            dc.Clear(Some(&D2D1_COLOR_F::default()));
            let b = |col: &D2D1_COLOR_F| dc.CreateSolidColorBrush(col, None);
            let rr = |r: Rect, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: r.0,
                    top: r.1,
                    right: r.2,
                    bottom: r.3,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let draw = |layout: &IDWriteTextLayout, x: f32, y: f32, br: &ID2D1SolidColorBrush| {
                dc.DrawTextLayout(at(x, y), layout, br, D2D1_DRAW_TEXT_OPTIONS_NONE);
            };
            let clip = |l: f32, t: f32, r: f32, bt: f32| {
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: l,
                        top: t,
                        right: r,
                        bottom: bt,
                    },
                    Default::default(),
                );
            };
            let (text_b, sec_b, stroke_b) = (b(&c.text)?, b(&c.text_secondary)?, b(&c.stroke)?);
            let (track_b, accent_b, ring_b) = (b(&c.track)?, b(&c.accent)?, b(&c.thumb_ring)?);
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr((0.0, 0.0, w, h), 8.0), &b(&c.fill)?);
            dc.DrawRoundedRectangle(
                &rr((half, half, w - half, h - half), 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            for (entry, top) in &entries {
                match entry {
                    MixEntry::Device(output) => {
                        let mid = top + LABEL_H / 2.0;
                        let name = {
                            let m = self.mixer.borrow();
                            if *output {
                                m.out_name.clone()
                            } else {
                                m.in_name.clone().unwrap_or_default()
                            }
                        };
                        clip(PAD, *top, w - PAD - 20.0, top + LABEL_H);
                        let (nl, _, nh) = text(&name)?;
                        draw(&nl, PAD, mid - nh / 2.0, &sec_b);
                        dc.PopAxisAlignedClip();
                        let (cl, cw, ch) = icon(GLYPH_CHEVRON)?;
                        draw(&cl, w - PAD - cw, mid - ch / 2.0, &sec_b);
                    }
                    MixEntry::AppsHeader => {
                        dc.FillRectangle(
                            &D2D_RECT_F {
                                left: 0.0,
                                top: top - 4.0,
                                right: w,
                                bottom: top - 4.0 + 1.0 / s,
                            },
                            &stroke_b,
                        );
                        let (al, _, ah) = text("Apps")?;
                        draw(&al, PAD, top + LABEL_H / 2.0 - ah / 2.0, &sec_b);
                    }
                    MixEntry::Row(which) => {
                        let ty = top + SLIDER_H / 2.0;
                        let (value, muted) = self.slider_value(*which);
                        match which {
                            Slider::App(i) => {
                                let (name, path) = self
                                    .mixer
                                    .borrow()
                                    .apps
                                    .get(*i)
                                    .map(|a| (a.name.clone(), a.path.clone()))
                                    .unwrap_or_default();
                                let icon_rect = D2D_RECT_F {
                                    left: PAD,
                                    top: ty - APP_ICON / 2.0,
                                    right: PAD + APP_ICON,
                                    bottom: ty + APP_ICON / 2.0,
                                };
                                let drawn = path.as_deref().and_then(|p| {
                                    let src = self.app_icon(p)?;
                                    let bmp = dc.CreateBitmapFromWicBitmap(&src, None).ok()?;
                                    dc.DrawBitmap(
                                        &bmp,
                                        Some(&icon_rect),
                                        if muted { 0.45 } else { 1.0 },
                                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                                        None,
                                        None,
                                    );
                                    Some(())
                                });
                                if drawn.is_none() {
                                    let (gl, gw, gh) = icon(status::volume_glyph(1.0, false))?;
                                    draw(&gl, PAD + (APP_ICON - gw) / 2.0, ty - gh / 2.0, &sec_b);
                                }
                                let name_x = PAD + APP_ICON + 8.0;
                                clip(name_x, *top, PAD + APP_NAME_W, top + SLIDER_H);
                                let (nl, _, nh) = text(&name)?;
                                draw(
                                    &nl,
                                    name_x,
                                    ty - nh / 2.0,
                                    if muted { &sec_b } else { &text_b },
                                );
                                dc.PopAxisAlignedClip();
                            }
                            _ => {
                                let btn = (PAD, ty - 14.0, PAD + BUTTON, ty + 14.0);
                                dc.FillRoundedRectangle(&rr(btn, 4.0), &b(&c.control_fill)?);
                                let glyph = if *which == Slider::Mic {
                                    if muted { GLYPH_MIC_OFF } else { GLYPH_MIC }
                                } else {
                                    status::volume_glyph(value, muted)
                                };
                                let (gl, gw, gh) = icon(glyph)?;
                                draw(&gl, PAD + BUTTON / 2.0 - gw / 2.0, ty - gh / 2.0, &text_b);
                            }
                        }
                        let (tl, tr) = self.track_for(*which);
                        let shown = if muted { 0.0 } else { value };
                        let thumb_x = tl + (tr - tl) * shown;
                        dc.FillRoundedRectangle(&rr((tl, ty - 2.0, tr, ty + 2.0), 2.0), &track_b);
                        dc.FillRoundedRectangle(
                            &rr((tl, ty - 2.0, thumb_x, ty + 2.0), 2.0),
                            &accent_b,
                        );
                        let circle = |r: f32| D2D1_ELLIPSE {
                            point: at(thumb_x, ty),
                            radiusX: r,
                            radiusY: r,
                        };
                        dc.FillEllipse(&circle(9.0), &ring_b);
                        dc.DrawEllipse(&circle(9.0), &stroke_b, 1.0 / s, None);
                        let dot = if self.drag.get() == Some(*which) {
                            4.5
                        } else {
                            5.5
                        };
                        dc.FillEllipse(&circle(dot), &accent_b);
                        let (pl, pw, ph) = text(&format!("{}%", (value * 100.0).round() as u32))?;
                        draw(&pl, w - PAD - pw, ty - ph / 2.0, &sec_b);
                    }
                }
            }
            self.draw_focus(&dc)?;
            self.surface.borrow().EndDraw()?;
        }
        self.gfx.commit()
    }

    fn pointer_mixer(&self, msg: u32, x: f32, y: f32) -> Action {
        if let Some(which) = self.drag.get() {
            let (tl, tr) = self.track_for(which);
            match msg {
                WM_MOUSEMOVE => {
                    self.set_slider(which, slider_value(x, tl, tr));
                    return Action::Redraw;
                }
                WM_LBUTTONUP => {
                    self.drag.set(None);
                    return Action::Redraw;
                }
                _ => {}
            }
        }
        if msg != WM_LBUTTONDOWN {
            return Action::None;
        }
        for (entry, top) in self.mixer_entries() {
            match entry {
                MixEntry::Device(output) if (top..top + LABEL_H).contains(&y) => {
                    self.show_page(Page::Devices(output));
                    return Action::None;
                }
                MixEntry::Row(which) if (top..top + SLIDER_H).contains(&y) => {
                    let (tl, tr) = self.track_for(which);
                    if x < tl - 8.0 {
                        self.toggle_slider_mute(which);
                    } else {
                        self.drag.set(Some(which));
                        self.set_slider(which, slider_value(x, tl, tr));
                    }
                    return Action::Redraw;
                }
                _ => {}
            }
        }
        Action::None
    }

    /// Keyboard-focusable controls on the current page, in Tab order.
    fn focusables(&self) -> Vec<Focusable> {
        let (w, h) = self.size();
        let item = |rect: Rect, label: String, slider: Option<Slider>| Focusable {
            rect,
            label,
            slider,
        };
        let pct = |v: f32| format!("{}%", (v * 100.0).round() as u32);
        let mut out = Vec::new();
        match self.page.get() {
            Page::Main if self.kind == PanelKind::Control => {
                let l = layout(self.kind);
                let r = self.radios.snapshot();
                let state = |b: Option<bool>| match b {
                    Some(true) => "on",
                    Some(false) => "off",
                    None => "unavailable",
                };
                if let (Some(t), Some(m)) = (l.wifi, l.wifi_more) {
                    out.push(item(
                        (t.0, t.1, m.0, t.3),
                        format!("Wi-Fi, {}", state(r.wifi)),
                        None,
                    ));
                    out.push(item(m, "Wi-Fi networks".into(), None));
                }
                if let (Some(t), Some(m)) = (l.bluetooth, l.bt_more) {
                    out.push(item(
                        (t.0, t.1, m.0, t.3),
                        format!("Bluetooth, {}", state(r.bluetooth)),
                        None,
                    ));
                    out.push(item(m, "Bluetooth devices".into(), None));
                }
                if let Some(t) = l.hotspot {
                    out.push(item(
                        t,
                        format!("Mobile hotspot, {}", state(r.hotspot)),
                        None,
                    ));
                }
                if let Some(t) = l.cast {
                    out.push(item(t, "Cast to a wireless display".into(), None));
                }
                let (level, muted) = self.volume();
                out.push(item(
                    l.mute,
                    format!("Mute, {}", if muted { "muted" } else { "not muted" }),
                    None,
                ));
                let (tl, tr, ty) = l.track;
                out.push(item(
                    (tl - 10.0, ty - 14.0, tr + 10.0, ty + 14.0),
                    format!("Volume, {}", pct(level)),
                    Some(Slider::Master),
                ));
                if let Some(s) = l.settings {
                    out.push(item(s, "Settings".into(), None));
                }
            }
            Page::Main if self.kind == PanelKind::Today => {
                let (prev, next, _, _, button, _) = today_layout();
                out.push(item(prev, "Previous month".into(), None));
                out.push(item(next, "Next month".into(), None));
                out.push(item(button, "Open notification center".into(), None));
            }
            Page::Main => {
                for (entry, top) in self.mixer_entries() {
                    match entry {
                        MixEntry::Device(output) => {
                            let m = self.mixer.borrow();
                            let name = if output {
                                m.out_name.clone()
                            } else {
                                m.in_name.clone().unwrap_or_default()
                            };
                            let kind = if output {
                                "Output device"
                            } else {
                                "Input device"
                            };
                            out.push(item(
                                (PAD - 4.0, top, w - PAD + 4.0, top + LABEL_H),
                                format!("{kind}, {name}"),
                                None,
                            ));
                        }
                        MixEntry::Row(which) => {
                            let ty = top + SLIDER_H / 2.0;
                            let (value, muted) = self.slider_value(which);
                            let name = match which {
                                Slider::Master => "Speakers".to_string(),
                                Slider::Mic => "Microphone".to_string(),
                                Slider::App(i) => self
                                    .mixer
                                    .borrow()
                                    .apps
                                    .get(i)
                                    .map(|a| a.name.clone())
                                    .unwrap_or_default(),
                            };
                            let button = match which {
                                Slider::App(_) => {
                                    (PAD - 4.0, ty - 14.0, PAD + APP_NAME_W, ty + 14.0)
                                }
                                _ => (PAD, ty - 14.0, PAD + BUTTON, ty + 14.0),
                            };
                            out.push(item(
                                button,
                                format!(
                                    "Mute {name}, {}",
                                    if muted { "muted" } else { "not muted" }
                                ),
                                None,
                            ));
                            let (tl, tr) = self.track_for(which);
                            out.push(item(
                                (tl - 10.0, ty - 14.0, tr + 10.0, ty + 14.0),
                                format!("{name} volume, {}", pct(value)),
                                Some(which),
                            ));
                        }
                        MixEntry::AppsHeader => {}
                    }
                }
            }
            _ => {
                let (title, switch_state, footer) = self.list_meta();
                let (back, switch) = self.list_header();
                out.push(item(back, "Back".into(), None));
                if let Some(on) = switch_state {
                    out.push(item(
                        switch,
                        format!("{title}, {}", if on { "on" } else { "off" }),
                        None,
                    ));
                }
                if let Ok(rows) = self.list_items() {
                    for (row, rect) in rows.iter().zip(self.list_rows()) {
                        let extra = row.right.map(|r| format!(", {r}")).unwrap_or_default();
                        out.push(item(rect, format!("{}{extra}", row.name), None));
                    }
                }
                out.push(item((0.0, h - FOOTER_H, w, h), footer.to_string(), None));
            }
        }
        out
    }

    /// Move keyboard focus by `delta` (wrapping) and announce it.
    fn move_focus(&self, delta: i32) {
        let n = self.focusables().len() as i32;
        if n == 0 {
            return;
        }
        let next = match self.focus.get() {
            None if delta >= 0 => 0,
            None => n - 1,
            Some(i) => (i as i32 + delta).rem_euclid(n),
        };
        self.focus.set(Some(next as usize));
        self.announce();
    }

    /// Activate the focused control as if it were clicked.
    fn activate_focus(&self) -> Action {
        let Some(f) = self
            .focus
            .get()
            .and_then(|i| self.focusables().into_iter().nth(i))
        else {
            return Action::None;
        };
        if f.slider.is_some() {
            return Action::None;
        }
        let (x, y) = ((f.rect.0 + f.rect.2) / 2.0, (f.rect.1 + f.rect.3) / 2.0);
        let action = self.pointer(WM_LBUTTONDOWN, x, y);
        let _ = self.pointer(WM_LBUTTONUP, x, y);
        action
    }

    /// Adjust the focused slider by `delta`; false if focus is not a slider.
    fn adjust_focus(&self, delta: f32) -> bool {
        let Some(which) = self
            .focus
            .get()
            .and_then(|i| self.focusables().into_iter().nth(i))
            .and_then(|f| f.slider)
        else {
            return false;
        };
        let (value, _) = self.slider_value(which);
        self.set_slider(which, value + delta);
        self.announce();
        true
    }

    /// Publish the focused control's description to UI Automation and raise
    /// a focus event so screen readers (Narrator, NVDA) announce it.
    fn announce(&self) {
        let label = self
            .focus
            .get()
            .and_then(|i| self.focusables().into_iter().nth(i))
            .map(|f| f.label)
            .unwrap_or_default();
        let title = match (self.kind, self.page.get()) {
            (_, Page::Wifi) => "Wi-Fi",
            (_, Page::Bluetooth) => "Bluetooth",
            (_, Page::Devices(true)) => "Output devices",
            (_, Page::Devices(false)) => "Input devices",
            (PanelKind::Volume, _) => "Volume",
            (PanelKind::Control, _) => "Control Center",
            (PanelKind::Today, _) => "Today",
        };
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = if label.is_empty() {
            title.to_string()
        } else {
            format!("{title}: {label}")
        };
        // SAFETY: valid provider for this live window.
        let _ =
            unsafe { UiaRaiseAutomationEvent(&self.provider, UIA_AutomationFocusChangedEventId) };
    }

    /// Fluent-style focus ring around the focused control (keyboard use only).
    fn draw_focus(&self, dc: &ID2D1DeviceContext) -> Result<()> {
        let Some(f) = self
            .focus
            .get()
            .and_then(|i| self.focusables().into_iter().nth(i))
        else {
            return Ok(());
        };
        let r = f.rect;
        let ring = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.0 - 2.0,
                top: r.1 - 2.0,
                right: r.2 + 2.0,
                bottom: r.3 + 2.0,
            },
            radiusX: 6.0,
            radiusY: 6.0,
        };
        // SAFETY: called between BeginDraw and EndDraw on this context.
        unsafe {
            let brush = dc.CreateSolidColorBrush(&self.colors.text, None)?;
            dc.DrawRoundedRectangle(&ring, &brush, 2.0, None);
        }
        Ok(())
    }

    fn key(&self, vk: u16) -> bool {
        let (level, _) = self.volume();
        match vk {
            v if v == VK_RIGHT.0 || v == VK_UP.0 => self.set_volume(level + 0.02),
            v if v == VK_LEFT.0 || v == VK_DOWN.0 => self.set_volume(level - 0.02),
            0x4D /* M */ => self.toggle_mute(),
            0x57 /* W */ if self.kind == PanelKind::Control => self.radios.toggle(Which::Wifi),
            0x42 /* B */ if self.kind == PanelKind::Control => {
                self.radios.toggle(Which::Bluetooth)
            }
            _ => return false,
        }
        true
    }
}

/// Open a Windows shell URI (Settings pages).
fn open_uri(uri: PCWSTR) {
    // SAFETY: static wide strings; no owner window needed.
    let _ = unsafe { ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL) };
}

/// Register the panel window class once per process.
pub fn register_class(hinst: windows::Win32::Foundation::HINSTANCE) -> Result<()> {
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

/// Everything a panel needs from the bar process.
pub struct PanelDeps {
    /// Shared graphics devices.
    pub gfx: Rc<Gfx>,
    /// Default output endpoint, if any.
    pub endpoint: Option<IAudioEndpointVolume>,
    /// Radio worker.
    pub radios: Rc<Radios>,
    /// Native Wi-Fi session.
    pub wifi: Rc<Wifi>,
    /// Core Audio access for the mixer.
    pub audio: Rc<Audio>,
    /// App icon loader.
    pub icons: Rc<Icons>,
    /// Frosted-glass compositor, if transparency effects are on.
    pub backdrop: Option<Rc<crate::backdrop::Backdrop>>,
    /// UI thread for close requests.
    pub owner_thread: u32,
}

/// An open panel. Dropping it destroys the window.
pub struct Panel {
    hwnd: HWND,
    _target: IDCompositionTarget,
    /// Frosted-glass layer behind the content (None if transparency is off).
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut PanelData,
    /// Which panel this is.
    pub kind: PanelKind,
}

impl Panel {
    /// Open `kind` under `anchor` (screen px) on a monitor with horizontal
    /// bounds `monitor` and the given DPI.
    pub fn open(
        deps: PanelDeps,
        kind: PanelKind,
        anchor: (i32, i32),
        monitor: (i32, i32),
        dpi: u32,
        mode: Mode,
    ) -> Result<Self> {
        let s = dpi as f32 / 96.0;
        let (w, h) = kind.size();
        let size = ((w * s).round() as i32, (h * s).round() as i32);
        let (x, y) = place(anchor, size, monitor.0, monitor.1, (8.0 * s).round() as i32);
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                kind.title(),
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
        let (target, visual, surface) = unsafe {
            let target = deps.gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = deps.gfx.dcomp.CreateVisual()?;
            let surface = deps.gfx.dcomp.CreateSurface(
                size.0 as u32,
                size.1 as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            (target, visual, surface)
        };
        let name = std::sync::Arc::new(std::sync::Mutex::new(String::from(match kind {
            PanelKind::Volume => "Volume",
            PanelKind::Control => "Control Center",
            PanelKind::Today => "Today",
        })));
        let backdrop_target = deps.backdrop.as_ref().and_then(|b| b.attach(hwnd).ok());
        let data = Box::into_raw(Box::new(PanelData {
            kind,
            gfx: deps.gfx,
            hwnd,
            visual,
            surface: RefCell::new(surface),
            page: Cell::new(Page::Main),
            wifi_list: RefCell::new(WifiList::Networks(Vec::new())),
            wifi: deps.wifi,
            audio: deps.audio,
            mixer: RefCell::new(Mixer::default()),
            drag: Cell::new(None),
            devices: RefCell::new(Vec::new()),
            icons: deps.icons,
            icon_cache: RefCell::new(std::collections::HashMap::new()),
            dpi,
            colors: colors(mode, system_accent(), backdrop_target.is_some()),
            endpoint: deps.endpoint,
            radios: deps.radios,
            dragging: Cell::new(false),
            owner_thread: deps.owner_thread,
            focus: Cell::new(None),
            provider: crate::uia::BarProvider::create(hwnd, name.clone()),
            name,
            month_offset: Cell::new(0),
            stats: Cell::new(crate::today::Stats::default()),
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            if kind == PanelKind::Today {
                crate::today::reset();
                (*data).stats.set(crate::today::sample());
                // CPU use needs a second sample; refresh every 2 s while open.
                windows::Win32::UI::WindowsAndMessaging::SetTimer(
                    Some(hwnd),
                    TODAY_TIMER,
                    2000,
                    None,
                );
            }
            if kind == PanelKind::Volume {
                (*data).load_mixer();
                // Fit the window to the mixer's content.
                (*data).show_page(Page::Main);
            }
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            // Allowed: our process received the click that opened the panel.
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
            kind,
        })
    }

    /// Start in keyboard mode with the first control focused (hotkey open).
    pub fn focus_first(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.focus.set(Some(0));
            d.announce();
            let _ = d.draw();
        }
    }

    /// Switch to the Wi-Fi page (tests and screenshots).
    pub fn show_wifi(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.show_page(Page::Wifi);
        }
    }

    /// Switch to the output-device picker (tests and screenshots).
    pub fn show_output_devices(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.show_page(Page::Devices(true));
        }
    }

    /// Switch to the Bluetooth page (tests and screenshots).
    pub fn show_bluetooth(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            d.show_page(Page::Bluetooth);
        }
    }

    /// Redraw after an external change (volume, radios, battery).
    pub fn refresh(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            if d.kind == PanelKind::Volume {
                for a in d.mixer.borrow_mut().apps.iter_mut() {
                    a.reload();
                }
            }
            if d.page.get() == Page::Bluetooth {
                // Device count may change: re-fit the page (no scan involved).
                d.show_page(Page::Bluetooth);
                return;
            }
            if d.page.get() == Page::Wifi {
                let list = d.wifi.list();
                let changed = *d.wifi_list.borrow() != list;
                *d.wifi_list.borrow_mut() = list;
                if changed {
                    // Row count may differ: resize to fit.
                    d.show_page(Page::Wifi);
                    return;
                }
            }
            let _ = d.draw();
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: clear USERDATA before destroying so the wndproc never sees a
        // dangling pointer; free the data last.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is 0 or a live PanelData owned by the Panel.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PanelData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let close = || {
        // SAFETY: posting to our own UI thread.
        let _ =
            unsafe { PostThreadMessageW(d.owner_thread, WM_APP_CLOSE_PANEL, WPARAM(0), LPARAM(0)) };
    };
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_TIMER && wparam.0 == TODAY_TIMER {
        d.stats.set(crate::today::sample());
        let _ = d.draw();
        return LRESULT(0);
    }
    match msg {
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            close();
            LRESULT(0)
        }
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this panel's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            // SAFETY: reads the current keyboard state; no preconditions.
            let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
            let focused = d.focus.get().is_some();
            match vk {
                v if v == VK_ESCAPE.0 => {
                    if d.page.get() != Page::Main {
                        d.show_page(Page::Main);
                        d.announce();
                    } else {
                        close();
                    }
                }
                v if v == VK_TAB.0 => d.move_focus(if shift { -1 } else { 1 }),
                v if (v == VK_RETURN.0 || v == VK_SPACE.0) && focused => {
                    if d.activate_focus() == Action::Close {
                        close();
                        return LRESULT(0);
                    }
                    d.announce();
                }
                v if (v == VK_LEFT.0 || v == VK_DOWN.0) && d.adjust_focus(-0.02) => {}
                v if (v == VK_RIGHT.0 || v == VK_UP.0) && d.adjust_focus(0.02) => {}
                v if v == VK_DOWN.0 && focused => d.move_focus(1),
                v if v == VK_UP.0 && focused => d.move_focus(-1),
                v => {
                    d.key(v);
                }
            }
            let _ = d.draw();
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP => {
            let s = d.scale();
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
            match d.pointer(msg, x, y) {
                Action::Redraw => {
                    // SAFETY: capture keeps drag events while the pointer leaves the panel.
                    unsafe {
                        if msg == WM_LBUTTONDOWN && (d.dragging.get() || d.drag.get().is_some()) {
                            SetCapture(hwnd);
                        } else if msg == WM_LBUTTONUP {
                            let _ = ReleaseCapture();
                        }
                    }
                    let _ = d.draw();
                }
                Action::Close => close(),
                Action::None => {}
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
    fn slider_maps_and_clamps() {
        assert_eq!(slider_value(50.0, 0.0, 100.0), 0.5);
        assert_eq!(slider_value(-5.0, 0.0, 100.0), 0.0);
        assert_eq!(slider_value(500.0, 0.0, 100.0), 1.0);
        assert_eq!(slider_value(5.0, 10.0, 10.0), 0.0);
    }

    #[test]
    fn placement_centres_and_clamps_to_monitor() {
        assert_eq!(place((1000, 38), (400, 140), 0, 2560, 10), (800, 48));
        assert_eq!(place((2550, 38), (400, 140), 0, 2560, 10), (2150, 48));
        assert_eq!(place((-1900, 38), (400, 140), -1920, 0, 10), (-1910, 48));
    }

    #[test]
    fn control_layout_regions_fit_and_do_not_overlap() {
        let (w, h) = PanelKind::Control.size();
        let l = layout(PanelKind::Control);
        let (wifi, bt, set) = (
            l.wifi.expect("wifi"),
            l.bluetooth.expect("bt"),
            l.settings.expect("settings"),
        );
        for r in [wifi, bt, set, l.mute] {
            assert!(
                r.0 >= 0.0 && r.1 >= 0.0 && r.2 <= w && r.3 <= h,
                "{r:?} outside {w}x{h}"
            );
        }
        assert!(wifi.2 <= bt.0, "tiles overlap");
        let (hs, cast) = (l.hotspot.expect("hotspot"), l.cast.expect("cast"));
        assert!(
            hs.1 >= wifi.3 && cast.1 >= bt.3,
            "second tile row overlaps first"
        );
        assert!(hs.2 <= cast.0, "second-row tiles overlap");
        assert!(l.mute.1 >= hs.3, "volume row overlaps tiles");
        assert!(set.1 >= l.mute.3, "footer overlaps volume row");
        assert!(h <= 230.0, "compact: {h}");
    }

    #[test]
    fn text_on_accent_follows_accent_brightness() {
        assert_eq!(
            on_accent(rgba(0x0078D4, 1.0)).r,
            1.0,
            "default blue -> white"
        );
        assert_eq!(
            on_accent(rgba(0x99EBFF, 1.0)).r,
            0.0,
            "light accent -> black"
        );
        assert_eq!(
            on_accent(rgba(0x4C5A6B, 1.0)).r,
            1.0,
            "dark grey-blue -> white"
        );
    }

    #[test]
    fn wifi_page_height_is_bounded() {
        assert_eq!(wifi_page_height(0), wifi_page_height(1), "message row");
        assert_eq!(wifi_page_height(50), wifi_page_height(MAX_ROWS), "capped");
        assert!(wifi_page_height(MAX_ROWS) <= 380.0, "compact");
    }

    #[test]
    fn chevrons_are_inside_their_tiles() {
        let l = layout(PanelKind::Control);
        for (t, m) in [
            (l.wifi.expect("tile"), l.wifi_more.expect("chevron")),
            (l.bluetooth.expect("tile"), l.bt_more.expect("chevron")),
        ] {
            assert!(m.0 > t.0 && m.2 == t.2 && m.1 == t.1 && m.3 == t.3);
        }
    }

    #[test]
    fn mixer_layout_stacks_without_gaps_or_overlap() {
        let e = mixer_entries(true, 3);
        assert_eq!(e.len(), 2 + 2 + 1 + 3);
        for pair in e.windows(2) {
            assert!(pair[1].1 > pair[0].1, "entries go down the panel");
        }
        assert_eq!(e[1].0, MixEntry::Row(Slider::Master));
        assert_eq!(e[3].0, MixEntry::Row(Slider::Mic));
        assert_eq!(e[7].0, MixEntry::Row(Slider::App(2)));
    }

    #[test]
    fn mixer_height_is_compact_and_capped() {
        assert!(mixer_height(false, 0) < 90.0, "{}", mixer_height(false, 0));
        assert!(mixer_height(true, 0) < mixer_height(true, 1));
        assert_eq!(mixer_height(true, 50), mixer_height(true, MAX_APPS));
        assert!(mixer_height(true, MAX_APPS) <= 430.0);
    }
}
