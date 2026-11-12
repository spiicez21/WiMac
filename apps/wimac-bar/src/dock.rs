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

use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, ID2D1DeviceContext,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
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
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SetWindowLongPtrW,
    ShowWindow, WM_APP, WM_GETOBJECT, WM_LBUTTONUP, WM_MOUSEMOVE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, HSTRING, PCWSTR, Result, w};
use windows_numerics::Matrix3x2;

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::running::{RunningApp, path_key};
use crate::theme::{self, Mode, Palette};
use crate::uia::BarProvider;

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
                name: crate::audio::file_description(&r.path)
                    .unwrap_or_else(|| crate::audio::app_name_from_path(&r.path)),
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

/// Pure: dock size in DIPs for `n` icons.
pub fn dock_size(n: usize) -> (f32, f32) {
    let n = n.max(1) as f32;
    (2.0 * PAD + n * ICON + (n - 1.0) * GAP, 2.0 * PAD + ICON)
}

/// Pure: left edge of icon `i` in DIPs.
fn icon_left(i: usize) -> f32 {
    PAD + i as f32 * (ICON + GAP)
}

/// Pure: which icon is under a point (DIPs), if any. Each icon owns half of
/// the gap on either side so there are no dead zones between icons.
pub fn hit(x: f32, y: f32, n: usize) -> Option<usize> {
    let (w, h) = dock_size(n);
    if n == 0 || !(0.0..h).contains(&y) || !(0.0..w).contains(&x) {
        return None;
    }
    // The end icons also own the outer padding next to them.
    let rel = (x - PAD + GAP / 2.0).max(0.0);
    Some(((rel / (ICON + GAP)) as usize).min(n - 1))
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
pub fn resolve_items(pinned: &[String]) -> Vec<DockItem> {
    let defaults;
    let paths = if pinned.is_empty() {
        defaults = default_pins();
        &defaults[..]
    } else {
        pinned
    };
    let mut out: Vec<DockItem> = Vec::new();
    for p in paths {
        if !Path::new(p).is_file() {
            continue;
        }
        let name = crate::audio::file_description(p).unwrap_or_else(|| {
            Path::new(p)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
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
    provider: IRawElementProviderSimple,
}

impl DockData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let (w, h) = dock_size(self.items.borrow().len());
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
            for (i, bitmap) in self.bitmaps.iter().enumerate() {
                let left = icon_left(i);
                if self.hover.get() == Some(i) {
                    let hl = D2D1_COLOR_F {
                        a: 0.12,
                        ..p.primary
                    };
                    dc.FillRoundedRectangle(
                        &rr(
                            left - 4.0,
                            PAD - 4.0,
                            left + ICON + 4.0,
                            PAD + ICON + 4.0,
                            8.0,
                        ),
                        &dc.CreateSolidColorBrush(&hl, None)?,
                    );
                }
                let rect = D2D_RECT_F {
                    left,
                    top: PAD,
                    right: left + ICON,
                    bottom: PAD + ICON,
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
                    let cx = icon_left(i) + ICON / 2.0;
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

    fn launch(&self, i: usize) {
        let Some(item) = self.items.borrow().get(i).cloned() else {
            return;
        };
        if let Some(window) = item.window {
            crate::running::activate(window);
            return;
        }
        let path = HSTRING::from(item.path.as_str());
        // SAFETY: valid wide strings that outlive the call; no owner window.
        let r = unsafe { ShellExecuteW(None, w!("open"), &path, None, None, SW_SHOWNORMAL) };
        if r.0 as isize <= 32 {
            eprintln!(
                "wimac-bar: could not launch {} ({})",
                item.name, r.0 as isize
            );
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
        mode: Mode,
        items: Vec<DockItem>,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let (w, h) = dock_size(items.len());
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
            provider: BarProvider::create(hwnd, name),
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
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
            if !d.tracking.replace(true) {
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
            let now = hit(x, y, d.items.borrow().len());
            if d.hover.replace(now) != now {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            d.tracking.set(false);
            if d.hover.take().is_some() {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            if let Some(i) = hit(x, y, d.items.borrow().len()) {
                d.launch(i);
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
    fn size_grows_with_icons() {
        assert_eq!(dock_size(1), (60.0, 60.0));
        assert_eq!(dock_size(3), (2.0 * PAD + 3.0 * ICON + 2.0 * GAP, 60.0));
    }

    #[test]
    fn hit_testing_has_no_dead_zones_between_icons() {
        let n = 3;
        assert_eq!(hit(PAD + 1.0, 30.0, n), Some(0));
        // Middle of the gap between icons 0 and 1 belongs to icon 1's half.
        assert_eq!(hit(PAD + ICON + GAP / 2.0 + 0.1, 30.0, n), Some(1));
        assert_eq!(hit(PAD + ICON + GAP / 2.0 - 0.1, 30.0, n), Some(0));
        assert_eq!(hit(dock_size(n).0 - 1.0, 30.0, n), Some(2));
        assert_eq!(hit(1.0, 30.0, n), Some(0), "left padding belongs to icon 0");
        assert_eq!(hit(-1.0, 30.0, n), None);
        assert_eq!(hit(5.0, 30.0, 0), None);
        assert_eq!(hit(20.0, 61.0, n), None);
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
        let items = resolve_items(&[r"Z:\definitely\missing.exe".to_string()]);
        assert!(items.is_empty());
    }
}
