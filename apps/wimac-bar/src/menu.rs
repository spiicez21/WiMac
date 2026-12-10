//! A small Windows 11 style context menu (used by the dock).
//!
//! Drawn by WiMac rather than with `TrackPopupMenu`, because native menus only
//! follow dark mode through undocumented APIs. It is activated so it gets
//! keyboard input (Up/Down/Enter/Esc) and closes when it loses activation.
//! The choice is posted to the UI thread as [`WM_APP_MENU_PICK`].

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UIA_AutomationFocusChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SPACE, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOW, SetForegroundWindow,
    SetWindowLongPtrW, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_GETOBJECT, WM_KEYDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::theme::Mode;
use crate::uia::BarProvider;

/// Thread message: `wParam` = the menu's tag, `lParam` = chosen index, or -1
/// when the menu closed without a choice.
pub const WM_APP_MENU_PICK: u32 = WM_APP + 9;
const CLASS_NAME: PCWSTR = w!("WiMacMenu");

/// Row height, padding and minimum width in DIPs.
const ROW_H: f32 = 32.0;
const PAD: f32 = 4.0;
const TEXT_X: f32 = 12.0;
const MIN_W: f32 = 180.0;

/// Pure: menu size in DIPs for `n` rows whose widest label is `text_w`.
pub fn menu_size(n: usize, text_w: f32) -> (f32, f32) {
    (
        (text_w + 2.0 * TEXT_X + 2.0 * PAD).max(MIN_W),
        2.0 * PAD + n as f32 * ROW_H,
    )
}

/// Pure: row under `y` (DIPs), if any.
pub fn row_at(y: f32, n: usize) -> Option<usize> {
    let r = ((y - PAD) / ROW_H).floor();
    (r >= 0.0 && (r as usize) < n).then_some(r as usize)
}

/// Pure: top-left (px) for a menu of `size` px whose bottom centre sits just
/// above `anchor`, kept inside `[mon_left, mon_right)`.
pub fn place(anchor: (i32, i32), size: (i32, i32), mon: (i32, i32), gap: i32) -> (i32, i32) {
    let x = (anchor.0 - size.0 / 2).clamp(mon.0 + gap, (mon.1 - gap - size.0).max(mon.0 + gap));
    (x, anchor.1 - gap - size.1)
}

struct MenuData {
    gfx: Rc<Gfx>,
    surface: IDCompositionSurface,
    dpi: u32,
    dark: bool,
    glass: bool,
    items: Vec<String>,
    hover: Cell<Option<usize>>,
    tag: usize,
    owner_thread: u32,
    /// Set once a choice (or cancel) was posted, so it is posted only once.
    done: Cell<bool>,
    name: Arc<Mutex<String>>,
    provider: IRawElementProviderSimple,
}

impl MenuData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn finish(&self, choice: Option<usize>) {
        if self.done.replace(true) {
            return;
        }
        let pick = choice.map(|c| c as isize).unwrap_or(-1);
        // SAFETY: plain message to our own UI thread.
        let _ = unsafe {
            PostThreadMessageW(
                self.owner_thread,
                WM_APP_MENU_PICK,
                WPARAM(self.tag),
                LPARAM(pick),
            )
        };
    }

    fn announce(&self) {
        let label = self
            .hover
            .get()
            .and_then(|i| self.items.get(i))
            .cloned()
            .unwrap_or_default();
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = format!("Menu: {label}");
        // SAFETY: valid provider for this live window.
        let _ =
            unsafe { UiaRaiseAutomationEvent(&self.provider, UIA_AutomationFocusChangedEventId) };
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let rgba = |hex: u32, a: f32| D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        };
        let fill_a = if self.glass { 0.82 } else { 1.0 };
        let (fill, stroke, text, hover) = if self.dark {
            (
                rgba(0x2C2C2C, fill_a),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 1.0),
                rgba(0xFFFFFF, 0.08),
            )
        } else {
            (
                rgba(0xF9F9F9, fill_a),
                rgba(0x000000, 0.06),
                rgba(0x000000, 0.9),
                rgba(0x000000, 0.05),
            )
        };
        let layouts = self
            .items
            .iter()
            .map(|t| self.gfx.layout(t, &self.gfx.regular))
            .collect::<Result<Vec<_>>>()?;
        let text_w = layouts.iter().map(|l| l.1).fold(0.0, f32::max);
        let (w, h) = menu_size(self.items.len(), text_w);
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
            let half = 0.5 / s;
            dc.FillRoundedRectangle(
                &rr(0.0, 0.0, w, h, 8.0),
                &dc.CreateSolidColorBrush(&fill, None)?,
            );
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 8.0),
                &dc.CreateSolidColorBrush(&stroke, None)?,
                1.0 / s,
                None,
            );
            let text_b = dc.CreateSolidColorBrush(&text, None)?;
            for (i, (layout, _, th)) in layouts.iter().enumerate() {
                let top = PAD + i as f32 * ROW_H;
                if self.hover.get() == Some(i) {
                    dc.FillRoundedRectangle(
                        &rr(PAD, top + 2.0, w - PAD, top + ROW_H - 2.0, 4.0),
                        &dc.CreateSolidColorBrush(&hover, None)?,
                    );
                }
                dc.DrawTextLayout(
                    Vector2 {
                        X: PAD + TEXT_X,
                        Y: top + (ROW_H - th) / 2.0,
                    },
                    layout,
                    &text_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }
}

/// Register the menu window class once per process.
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

/// What the menu needs from its owner.
pub struct MenuSpec {
    /// Row labels, top to bottom.
    pub items: Vec<String>,
    /// Echoed back in `WM_APP_MENU_PICK` so the owner knows what it was for.
    pub tag: usize,
    /// Bottom-centre anchor in screen px (the menu opens above it).
    pub anchor: (i32, i32),
    /// Monitor horizontal bounds in px.
    pub monitor: (i32, i32),
    /// Monitor DPI.
    pub dpi: u32,
    /// Light or dark.
    pub mode: Mode,
    /// UI thread that receives the pick.
    pub owner_thread: u32,
    /// Open below the anchor (from the top of the screen) instead of above.
    pub drop_down: bool,
}

/// An open menu. Dropping it destroys the window.
pub struct Menu {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut MenuData,
}

impl Menu {
    /// Open the menu and take keyboard focus.
    pub fn open(gfx: Rc<Gfx>, backdrop: Option<&Backdrop>, spec: MenuSpec) -> Result<Self> {
        let s = spec.dpi as f32 / 96.0;
        let text_w = spec
            .items
            .iter()
            .filter_map(|t| gfx.layout(t, &gfx.regular).ok())
            .map(|l| l.1)
            .fold(0.0, f32::max);
        let (w, h) = menu_size(spec.items.len(), text_w);
        let size = ((w * s).round() as i32, (h * s).round() as i32);
        let gap = (6.0 * s).round() as i32;
        let (x, mut y) = place(spec.anchor, size, spec.monitor, gap);
        if spec.drop_down {
            y = spec.anchor.1 + gap;
        }
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("Menu"),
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
        let dark = BOOL::from(spec.mode == Mode::Dark);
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
        let backdrop_target = backdrop.and_then(|b| b.attach(hwnd).ok());
        let name = Arc::new(Mutex::new(String::from("Menu")));
        let data = Box::into_raw(Box::new(MenuData {
            gfx,
            surface,
            dpi: spec.dpi,
            dark: spec.mode == Mode::Dark,
            glass: backdrop_target.is_some(),
            items: spec.items,
            hover: Cell::new(None),
            tag: spec.tag,
            owner_thread: spec.owner_thread,
            done: Cell::new(false),
            provider: BarProvider::create(hwnd, name.clone()),
            name,
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            // Allowed: our process received the right-click that opened it.
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
    }
}

impl Drop for Menu {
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
    // SAFETY: USERDATA is 0 or a live MenuData owned by the Menu.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const MenuData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let n = d.items.len();
    let y = || ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / d.scale();
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            d.finish(None);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let row = row_at(y(), n);
            if d.hover.replace(row) != row {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(r) = row_at(y(), n) {
                d.finish(Some(r));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let cur = d.hover.get();
            if vk == VK_ESCAPE.0 {
                d.finish(None);
            } else if (vk == VK_RETURN.0 || vk == VK_SPACE.0) && cur.is_some() {
                d.finish(cur);
            } else if n > 0 && (vk == VK_DOWN.0 || vk == VK_UP.0) {
                let next = match (cur, vk == VK_DOWN.0) {
                    (None, true) => 0,
                    (None, false) => n - 1,
                    (Some(i), true) => (i + 1) % n,
                    (Some(i), false) => (i + n - 1) % n,
                };
                d.hover.set(Some(next));
                d.announce();
                let _ = d.draw();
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
    fn size_has_a_minimum_and_fits_rows() {
        assert_eq!(menu_size(3, 40.0), (MIN_W, 2.0 * PAD + 3.0 * ROW_H));
        assert_eq!(menu_size(1, 300.0).0, 300.0 + 2.0 * TEXT_X + 2.0 * PAD);
    }

    #[test]
    fn rows_are_hit_by_y() {
        assert_eq!(row_at(PAD + 1.0, 3), Some(0));
        assert_eq!(row_at(PAD + ROW_H + 1.0, 3), Some(1));
        assert_eq!(row_at(1.0, 3), None, "top padding");
        assert_eq!(row_at(PAD + 3.0 * ROW_H + 1.0, 3), None, "bottom padding");
    }

    #[test]
    fn opens_above_anchor_and_stays_on_screen() {
        assert_eq!(place((1000, 1500), (200, 100), (0, 2560), 8), (900, 1392));
        assert_eq!(place((2550, 1500), (200, 100), (0, 2560), 8), (2352, 1392));
    }
}
