//! The launcher: a Spotlight-style app search opened with Win+Alt+Space.
//!
//! Type to filter installed apps (desktop and Store apps from the Apps
//! folder), Up/Down to choose, Enter to launch, Esc or click away to close.
//! The window grows to fit the results; no timers run while it is idle.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT,
    ID2D1DeviceContext,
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
    IRawElementProviderSimple, UIA_AutomationFocusChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_CHAR, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::apps_index::{AppEntry, AppIndex};
use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::theme::Mode;
use crate::uia::BarProvider;

/// Thread message: the launcher wants to close.
pub const WM_APP_LAUNCHER_CLOSE: u32 = WM_APP + 11;
const CLASS_NAME: PCWSTR = w!("WiMacLauncher");

const WIDTH: f32 = 600.0;
const BOX_H: f32 = 56.0;
const ROW_H: f32 = 44.0;
const LIST_PAD: f32 = 6.0;
const ICON: f32 = 28.0;
const PAD: f32 = 16.0;
/// Most results shown.
pub const MAX_RESULTS: usize = 8;
const GLYPH_SEARCH: char = '\u{E721}';

/// Pure: launcher height in DIPs for `n` results.
pub fn height(n: usize) -> f32 {
    if n == 0 {
        BOX_H
    } else {
        BOX_H + 2.0 * LIST_PAD + n.min(MAX_RESULTS) as f32 * ROW_H
    }
}

/// Pure: result row under `y` (DIPs).
pub fn row_at(y: f32, n: usize) -> Option<usize> {
    let r = ((y - BOX_H - LIST_PAD) / ROW_H).floor();
    (r >= 0.0 && (r as usize) < n).then_some(r as usize)
}

/// Pure: apply a typed character to the query. Backspace removes one
/// character; Ctrl+Backspace (0x7F) removes the last word; other control
/// characters are ignored.
pub fn edit_query(query: &mut String, ch: char) {
    match ch {
        '\u{8}' => {
            query.pop();
        }
        '\u{7f}' => {
            let trimmed = query.trim_end().len();
            let cut = query[..trimmed].rfind(' ').map(|i| i + 1).unwrap_or(0);
            query.truncate(cut);
        }
        c if !c.is_control() => query.push(c),
        _ => {}
    }
}

struct LauncherData {
    gfx: Rc<Gfx>,
    icons: Rc<Icons>,
    index: AppIndex,
    hwnd: HWND,
    visual: IDCompositionVisual2,
    surface: RefCell<IDCompositionSurface>,
    dpi: u32,
    dark: bool,
    glass: bool,
    query: RefCell<String>,
    results: RefCell<Vec<AppEntry>>,
    selected: Cell<usize>,
    icon_cache: RefCell<HashMap<String, Option<IWICBitmapSource>>>,
    owner_thread: u32,
    /// Close requested once only.
    closing: Cell<bool>,
    name: Arc<Mutex<String>>,
    provider: IRawElementProviderSimple,
}

impl LauncherData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn close(&self) {
        if !self.closing.replace(true) {
            // SAFETY: plain message to our own UI thread.
            let _ = unsafe {
                PostThreadMessageW(
                    self.owner_thread,
                    WM_APP_LAUNCHER_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    /// Re-run the search, resize to fit, redraw, and announce the selection.
    fn update(&self) {
        let results = self.index.search(&self.query.borrow(), MAX_RESULTS);
        let resized = results.len() != self.results.borrow().len();
        *self.results.borrow_mut() = results;
        self.selected.set(0);
        if resized {
            self.resize();
        }
        let _ = self.draw();
        self.announce();
    }

    fn resize(&self) {
        let s = self.scale();
        let n = self.results.borrow().len();
        let (pw, ph) = ((WIDTH * s).round() as i32, (height(n) * s).round() as i32);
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
    }

    fn announce(&self) {
        let q = self.query.borrow().clone();
        let sel = self
            .results
            .borrow()
            .get(self.selected.get())
            .map(|a| a.name.clone());
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = match sel {
            Some(n) => format!("Search apps: {q}. {n}"),
            None if q.is_empty() => "Search apps".to_string(),
            None => format!("Search apps: {q}. No results"),
        };
        // SAFETY: valid provider for this live window.
        let _ =
            unsafe { UiaRaiseAutomationEvent(&self.provider, UIA_AutomationFocusChangedEventId) };
    }

    fn icon(&self, path: &str) -> Option<IWICBitmapSource> {
        if let Some(hit) = self.icon_cache.borrow().get(path) {
            return hit.clone();
        }
        let loaded = self
            .icons
            .load_shell(path, (ICON * self.scale()).round() as u32);
        self.icon_cache
            .borrow_mut()
            .insert(path.to_string(), loaded.clone());
        loaded
    }

    fn launch_selected(&self) {
        let path = self
            .results
            .borrow()
            .get(self.selected.get())
            .map(|a| a.path.clone());
        if let Some(p) = path {
            crate::dock::launch_path(&p);
            self.close();
        }
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let results = self.results.borrow().clone();
        let (w, h) = (WIDTH, height(results.len()));
        let rgba = |hex: u32, a: f32| D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        };
        let fill_a = if self.glass { 0.82 } else { 1.0 };
        let (fill, stroke, text, secondary, select) = if self.dark {
            (
                rgba(0x2C2C2C, fill_a),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 1.0),
                rgba(0xFFFFFF, 0.70),
                rgba(0xFFFFFF, 0.09),
            )
        } else {
            (
                rgba(0xF9F9F9, fill_a),
                rgba(0x000000, 0.06),
                rgba(0x000000, 0.9),
                rgba(0x000000, 0.6),
                rgba(0x000000, 0.06),
            )
        };
        let query = self.query.borrow().clone();
        let (q_layout, q_w, q_h) = if query.is_empty() {
            g.layout("Search apps", &g.large)?
        } else {
            g.layout(&query, &g.large)?
        };
        let (gl, _, gh) = g.layout(&GLYPH_SEARCH.to_string(), &g.icons)?;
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
            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            let half = 0.5 / s;
            let (text_b, sec_b, stroke_b) = (
                dc.CreateSolidColorBrush(&text, None)?,
                dc.CreateSolidColorBrush(&secondary, None)?,
                dc.CreateSolidColorBrush(&stroke, None)?,
            );
            dc.FillRoundedRectangle(
                &rr(0.0, 0.0, w, h, 8.0),
                &dc.CreateSolidColorBrush(&fill, None)?,
            );
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 8.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            // Search row: glyph, query (or placeholder), caret.
            let mid = BOX_H / 2.0;
            dc.DrawTextLayout(
                at(PAD, mid - gh / 2.0),
                &gl,
                &sec_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let tx = PAD + 28.0;
            let q_brush = if query.is_empty() { &sec_b } else { &text_b };
            dc.DrawTextLayout(
                at(tx, mid - q_h / 2.0),
                &q_layout,
                q_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let caret_x = if query.is_empty() { tx } else { tx + q_w };
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: caret_x + 1.0,
                    top: mid - 11.0,
                    right: caret_x + 1.0 + 1.5 / s * s.min(1.5),
                    bottom: mid + 11.0,
                },
                &text_b,
            );

            if !results.is_empty() {
                dc.FillRectangle(
                    &D2D_RECT_F {
                        left: 0.0,
                        top: BOX_H - 1.0 / s,
                        right: w,
                        bottom: BOX_H,
                    },
                    &stroke_b,
                );
            }
            for (i, app) in results.iter().enumerate() {
                let top = BOX_H + LIST_PAD + i as f32 * ROW_H;
                if i == self.selected.get() {
                    dc.FillRoundedRectangle(
                        &rr(LIST_PAD, top + 2.0, w - LIST_PAD, top + ROW_H - 2.0, 4.0),
                        &dc.CreateSolidColorBrush(&select, None)?,
                    );
                }
                let rect = D2D_RECT_F {
                    left: PAD,
                    top: top + (ROW_H - ICON) / 2.0,
                    right: PAD + ICON,
                    bottom: top + (ROW_H + ICON) / 2.0,
                };
                if let Some(bmp) = self
                    .icon(&app.path)
                    .and_then(|src| dc.CreateBitmapFromWicBitmap(&src, None).ok())
                {
                    dc.DrawBitmap(
                        &bmp,
                        Some(&rect),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
                let (nl, _, nh) = g.layout(&app.name, &g.regular)?;
                dc.DrawTextLayout(
                    at(PAD + ICON + 12.0, top + (ROW_H - nh) / 2.0),
                    &nl,
                    &text_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
            self.surface.borrow().EndDraw()?;
        }
        self.gfx.commit()
    }
}

/// Register the launcher window class once per process.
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

/// Shared resources the launcher uses.
pub struct LauncherDeps {
    /// Graphics devices.
    pub gfx: Rc<Gfx>,
    /// Icon loader.
    pub icons: Rc<Icons>,
    /// Installed apps.
    pub index: AppIndex,
    /// UI thread for close requests.
    pub owner_thread: u32,
}

/// An open launcher. Dropping it destroys the window.
pub struct Launcher {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut LauncherData,
}

impl Launcher {
    /// Open centred near the top of `display` and take keyboard focus.
    pub fn open(
        deps: LauncherDeps,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        mode: Mode,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let size = ((WIDTH * s).round() as i32, (height(0) * s).round() as i32);
        let work = display.work_area;
        let x = work.left + (work.right - work.left - size.0) / 2;
        let y = work.top + (work.bottom - work.top) / 5;
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("Search apps"),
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
        let backdrop_target = backdrop.and_then(|b| b.attach(hwnd).ok());
        let name = Arc::new(Mutex::new(String::from("Search apps")));
        let data = Box::into_raw(Box::new(LauncherData {
            gfx: deps.gfx,
            icons: deps.icons,
            index: deps.index,
            hwnd,
            visual,
            surface: RefCell::new(surface),
            dpi: display.dpi,
            dark: mode == Mode::Dark,
            glass: backdrop_target.is_some(),
            query: RefCell::new(String::new()),
            results: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            icon_cache: RefCell::new(HashMap::new()),
            owner_thread: deps.owner_thread,
            closing: Cell::new(false),
            provider: BarProvider::create(hwnd, name.clone()),
            name,
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOW);
            // Allowed: our process just received the hotkey.
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
    }

    /// Type text programmatically (tests and screenshots).
    pub fn type_text(&self, text: &str) {
        // SAFETY: `data` is valid while the launcher lives.
        if let Some(d) = unsafe { self.data.as_ref() } {
            for ch in text.chars() {
                edit_query(&mut d.query.borrow_mut(), ch);
            }
            d.update();
        }
    }
}

impl Drop for Launcher {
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
    // SAFETY: USERDATA is 0 or a live LauncherData owned by the Launcher.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const LauncherData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let y = || ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / d.scale();
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            d.close();
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32)
                && ch != '\r'
                && ch != '\u{1b}'
            {
                edit_query(&mut d.query.borrow_mut(), ch);
                d.update();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let n = d.results.borrow().len();
            if vk == VK_ESCAPE.0 {
                d.close();
            } else if vk == VK_RETURN.0 {
                d.launch_selected();
            } else if n > 0 && (vk == VK_DOWN.0 || vk == VK_UP.0) {
                let cur = d.selected.get();
                d.selected.set(if vk == VK_DOWN.0 {
                    (cur + 1) % n
                } else {
                    (cur + n - 1) % n
                });
                let _ = d.draw();
                d.announce();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(r) = row_at(y(), d.results.borrow().len())
                && d.selected.replace(r) != r
            {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(r) = row_at(y(), d.results.borrow().len()) {
                d.selected.set(r);
                d.launch_selected();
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
    fn height_grows_with_results_and_caps() {
        assert_eq!(height(0), BOX_H);
        assert_eq!(height(2), BOX_H + 2.0 * LIST_PAD + 2.0 * ROW_H);
        assert_eq!(height(50), height(MAX_RESULTS));
    }

    #[test]
    fn rows_hit_below_the_search_box() {
        assert_eq!(row_at(BOX_H + LIST_PAD + 1.0, 3), Some(0));
        assert_eq!(row_at(BOX_H - 1.0, 3), None);
        assert_eq!(row_at(BOX_H + LIST_PAD + 3.0 * ROW_H + 1.0, 3), None);
    }

    #[test]
    fn query_editing() {
        let mut q = String::new();
        for c in "visual stu".chars() {
            edit_query(&mut q, c);
        }
        edit_query(&mut q, '\u{8}');
        assert_eq!(q, "visual st");
        edit_query(&mut q, '\u{7f}');
        assert_eq!(q, "visual ");
        edit_query(&mut q, '\u{1}');
        assert_eq!(q, "visual ", "control characters ignored");
    }
}
