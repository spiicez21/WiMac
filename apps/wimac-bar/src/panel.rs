//! Drop-down panels anchored under bar icons, styled after Windows 11 Fluent
//! flyouts: 8 px rounded corners, hairline border, accent-filled slider with a
//! ringed thumb, Segoe Fluent Icons.
//!
//! A panel is activated so it can take keyboard input; it closes on Esc or when
//! it loses activation (click elsewhere). One panel is open at a time.

use std::cell::Cell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOW, SetForegroundWindow,
    SetWindowLongPtrW, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::Gfx;
use crate::status;
use crate::theme::Mode;

/// Thread message: open a panel. `wParam` = [`PanelKind`] as usize,
/// `lParam` = anchor point (screen px), x in the low 16 bits, y in the high 16.
pub const WM_APP_OPEN_PANEL: u32 = WM_APP + 5;
/// Thread message: close the open panel.
pub const WM_APP_CLOSE_PANEL: u32 = WM_APP + 6;
const CLASS_NAME: PCWSTR = w!("WiMacPanel");

/// Width and height of the volume panel in DIPs: one compact row.
const VOLUME_SIZE: (f32, f32) = (272.0, 52.0);
/// Panel padding (compact Fluent flyout rhythm).
const PAD: f32 = 12.0;
/// Square icon button size.
const BUTTON: f32 = 32.0;
/// Width reserved for the percentage label at the right.
const VALUE_W: f32 = 36.0;

/// Which panel to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    /// Volume slider and mute.
    Volume = 1,
}

impl PanelKind {
    /// Decode a `wParam`.
    pub fn from_wparam(v: usize) -> Option<Self> {
        (v == 1).then_some(Self::Volume)
    }
}

/// Fluent-style colours for panels.
#[derive(Debug, Clone, Copy)]
struct Colors {
    fill: D2D1_COLOR_F,
    stroke: D2D1_COLOR_F,
    text: D2D1_COLOR_F,
    text_secondary: D2D1_COLOR_F,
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

fn colors(mode: Mode, accent: D2D1_COLOR_F) -> Colors {
    match mode {
        // Windows 11 dark flyout tokens (acrylic fallback colours).
        Mode::Dark => Colors {
            fill: rgba(0x2C2C2C, 1.0),
            stroke: rgba(0xFFFFFF, 0.08),
            text: rgba(0xFFFFFF, 1.0),
            text_secondary: rgba(0xFFFFFF, 0.79),
            track: rgba(0xFFFFFF, 0.54),
            thumb_ring: rgba(0x454545, 1.0),
            control_fill: rgba(0xFFFFFF, 0.06),
            accent,
        },
        Mode::Light => Colors {
            fill: rgba(0xF9F9F9, 1.0),
            stroke: rgba(0x000000, 0.06),
            text: rgba(0x000000, 0.90),
            text_secondary: rgba(0x000000, 0.61),
            track: rgba(0x000000, 0.45),
            thumb_ring: rgba(0xFFFFFF, 1.0),
            control_fill: rgba(0xFFFFFF, 0.70),
            accent,
        },
    }
}

/// The Windows accent colour (`HKCU\Software\Microsoft\Windows\DWM\AccentColor`,
/// stored as 0xAABBGGRR). Read only; falls back to Windows' default blue.
pub fn system_accent() -> D2D1_COLOR_F {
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

/// State reachable from the panel's window procedure.
struct PanelData {
    gfx: Rc<Gfx>,
    surface: IDCompositionSurface,
    size_px: (u32, u32),
    dpi: u32,
    colors: Colors,
    endpoint: Option<IAudioEndpointVolume>,
    dragging: Cell<bool>,
    owner_thread: u32,
}

impl PanelData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    /// Slider track in DIPs: (left, right, centre y).
    fn track(&self) -> (f32, f32, f32) {
        let (w, _) = VOLUME_SIZE;
        (
            PAD + BUTTON + 14.0,
            w - PAD - VALUE_W - 6.0,
            VOLUME_SIZE.1 / 2.0,
        )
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
        let c = &self.colors;
        let g = &self.gfx;
        let s = self.scale();
        let (w, h) = VOLUME_SIZE;
        let (level, muted) = self.volume();
        let pct = format!("{}%", (level * 100.0).round() as u32);
        let (pct_l, pct_w, pct_h) = g.layout(&pct, &g.regular)?;
        let icon = status::volume_glyph(level, muted).to_string();
        let (icon_l, icon_w, icon_h) = g.layout(&icon, &g.icons)?;
        let (tl, tr, ty) = self.track();
        let thumb_x = tl + (tr - tl) * if muted { 0.0 } else { level };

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
            let b = |col: &D2D1_COLOR_F| dc.CreateSolidColorBrush(col, None);
            let rr = |l: f32, t: f32, r: f32, bt: f32, rad: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r,
                    bottom: bt,
                },
                radiusX: rad,
                radiusY: rad,
            };
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };

            // Card: fill + 1 px stroke, 8 DIP radius (DWM also rounds the window).
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr(0.0, 0.0, w, h, 8.0), &b(&c.fill)?);
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 8.0),
                &b(&c.stroke)?,
                1.0 / s,
                None,
            );

            // Row: [mute button] [slider] [percentage]
            dc.FillRoundedRectangle(
                &rr(PAD, ty - BUTTON / 2.0, PAD + BUTTON, ty + BUTTON / 2.0, 4.0),
                &b(&c.control_fill)?,
            );
            dc.DrawTextLayout(
                at(PAD + BUTTON / 2.0 - icon_w / 2.0, ty - icon_h / 2.0),
                &icon_l,
                &b(&c.text)?,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            dc.DrawTextLayout(
                at(w - PAD - pct_w, ty - pct_h / 2.0),
                &pct_l,
                &b(&c.text_secondary)?,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            // Slider: 4 DIP track, accent fill, 20 DIP ringed thumb with 12 DIP accent dot.
            dc.FillRoundedRectangle(&rr(tl, ty - 2.0, tr, ty + 2.0, 2.0), &b(&c.track)?);
            dc.FillRoundedRectangle(&rr(tl, ty - 2.0, thumb_x, ty + 2.0, 2.0), &b(&c.accent)?);
            let circle = |r: f32| D2D1_ELLIPSE {
                point: at(thumb_x, ty),
                radiusX: r,
                radiusY: r,
            };
            dc.FillEllipse(&circle(10.0), &b(&c.thumb_ring)?);
            dc.DrawEllipse(&circle(10.0), &b(&c.stroke)?, 1.0 / s, None);
            let dot = if self.dragging.get() { 5.0 } else { 6.0 };
            dc.FillEllipse(&circle(dot), &b(&c.accent)?);
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }

    /// Handle input in DIP coordinates; returns true if a redraw is needed.
    fn pointer(&self, msg: u32, x: f32, y: f32) -> bool {
        let (tl, tr, ty) = self.track();
        match msg {
            WM_LBUTTONDOWN
                if (y - ty).abs() <= BUTTON / 2.0 && (PAD..=PAD + BUTTON).contains(&x) =>
            {
                self.toggle_mute();
                true
            }
            WM_LBUTTONDOWN if (y - ty).abs() <= 14.0 && (tl - 10.0..=tr + 10.0).contains(&x) => {
                self.dragging.set(true);
                self.set_volume(slider_value(x, tl, tr));
                true
            }
            WM_MOUSEMOVE if self.dragging.get() => {
                self.set_volume(slider_value(x, tl, tr));
                true
            }
            WM_LBUTTONUP if self.dragging.get() => {
                self.dragging.set(false);
                true
            }
            _ => false,
        }
    }

    fn key(&self, vk: u16) -> bool {
        let (level, _) = self.volume();
        match vk {
            v if v == VK_RIGHT.0 || v == VK_UP.0 => self.set_volume(level + 0.02),
            v if v == VK_LEFT.0 || v == VK_DOWN.0 => self.set_volume(level - 0.02),
            0x4D /* M */ => self.toggle_mute(),
            _ => return false,
        }
        true
    }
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

/// An open panel. Dropping it destroys the window.
pub struct Panel {
    hwnd: HWND,
    _target: IDCompositionTarget,
    data: *mut PanelData,
    /// Which panel this is.
    pub kind: PanelKind,
}

impl Panel {
    /// Open `kind` under `anchor` (screen px) on a monitor with the given
    /// horizontal bounds and DPI.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        gfx: Rc<Gfx>,
        kind: PanelKind,
        anchor: (i32, i32),
        monitor: (i32, i32),
        dpi: u32,
        mode: Mode,
        endpoint: Option<IAudioEndpointVolume>,
        owner_thread: u32,
    ) -> Result<Self> {
        let s = dpi as f32 / 96.0;
        let size = (
            (VOLUME_SIZE.0 * s).round() as i32,
            (VOLUME_SIZE.1 * s).round() as i32,
        );
        let (x, y) = place(anchor, size, monitor.0, monitor.1, (8.0 * s).round() as i32);
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("Volume"),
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
        let data = Box::into_raw(Box::new(PanelData {
            gfx,
            surface,
            size_px: (size.0 as u32, size.1 as u32),
            dpi,
            colors: colors(mode, system_accent()),
            endpoint,
            dragging: Cell::new(false),
            owner_thread,
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            // Allowed: our process received the click that opened the panel.
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            _target: target,
            data,
            kind,
        })
    }

    /// Redraw after an external change (e.g. volume changed elsewhere).
    pub fn refresh(&self) {
        // SAFETY: `data` is valid while the panel lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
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
    match msg {
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            close();
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => {
            close();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if d.key(wparam.0 as u16) {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP => {
            let s = d.scale();
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / s;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / s;
            if d.pointer(msg, x, y) {
                // SAFETY: capture keeps drag events while the pointer leaves the panel.
                unsafe {
                    if msg == WM_LBUTTONDOWN && d.dragging.get() {
                        SetCapture(hwnd);
                    } else if msg == WM_LBUTTONUP {
                        let _ = ReleaseCapture();
                    }
                }
                let _ = d.draw();
            }
            let _ = d.size_px;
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
        // Centred under the anchor.
        assert_eq!(place((1000, 38), (400, 140), 0, 2560, 10), (800, 48));
        // Near the right edge: pushed left to keep the margin.
        assert_eq!(place((2550, 38), (400, 140), 0, 2560, 10), (2150, 48));
        // Second monitor on the left with negative coordinates.
        assert_eq!(place((-1900, 38), (400, 140), -1920, 0, 10), (-1910, 48));
    }
}
