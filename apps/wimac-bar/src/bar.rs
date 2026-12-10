//! One top bar window per display.

use std::sync::{Arc, Mutex};

use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ROUNDED_RECT, ID2D1DeviceContext, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW,
    GetWindowRect, IDC_ARROW, LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SetWindowLongPtrW, ShowWindow, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_GETOBJECT, WM_LBUTTONUP, WM_POWERBROADCAST, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMECHANGE,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::appbar;
use crate::gfx::Gfx;
use crate::panel::{PanelKind, WM_APP_OPEN_PANEL};
use crate::status::{self, Status, WM_APP_STATUS};
use crate::theme::{Mode, Palette};
use crate::uia::BarProvider;

/// Thread message: rebuild all bars (topology, DPI or theme changed).
pub const WM_APP_REBUILD: u32 = WM_APP + 1;
/// Thread message: redraw all bars (time zone or clock changed).
pub const WM_APP_REDRAW: u32 = WM_APP + 2;
/// App bar notification message (ABN_POSCHANGED etc.).
pub const WM_APP_APPBAR: u32 = WM_APP + 3;
/// Bar height in device-independent pixels.
pub const BAR_HEIGHT_DIP: f32 = 30.0;
/// Horizontal padding in DIPs.
const PAD: f32 = 12.0;
const CLASS_NAME: PCWSTR = w!("WiMacBar");

/// Clickable areas of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    /// The WiMac mark and name: opens WiMac Settings.
    Brand,
    /// A virtual-desktop pill: switches to that desktop.
    Desktop(usize),
    /// The "+" after the pills: creates a desktop.
    NewDesktop,
    /// A module's bar item (index into `module_host::items`).
    Module(usize),
    Volume,
    Network,
    Battery,
    Clock,
}

/// Per-window data reachable from the window procedure.
struct WindowData {
    provider: IRawElementProviderSimple,
    owner_thread: u32,
    /// Monitor bounds and bar height, for re-placing on app bar changes.
    monitor: wimac_platform::Rect,
    height_px: i32,
    /// Strip currently reserved; `None` if registration failed.
    granted: std::cell::Cell<Option<wimac_platform::Rect>>,
    /// Click zones in client pixels, `[left, right)`; updated on each draw.
    zones: std::cell::RefCell<Vec<(Zone, i32, i32)>>,
    /// Clicking the clock opens the Today panel instead of Windows'
    /// notification centre.
    clock_today: bool,
}

/// Register the bar window class once per process.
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
    // SAFETY: `wc` is fully initialised and the class name is a static string.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(windows_core::Error::from_thread());
    }
    Ok(())
}

/// A bar window with its composition resources.
pub struct Bar {
    hwnd: HWND,
    _target: IDCompositionTarget,
    /// Frosted-glass layer behind the content (None if transparency is off).
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    surface: IDCompositionSurface,
    width_px: u32,
    height_px: u32,
    dpi: u32,
    palette: Palette,
    name: Arc<Mutex<String>>,
    data: *mut WindowData,
    /// When to show the virtual-desktop indicator.
    workspaces: wimac_config::Workspaces,
}

impl Bar {
    /// Create a bar across the top edge of `display`.
    pub fn new(
        gfx: &Gfx,
        display: &DisplayInfo,
        mode: Mode,
        palette: Palette,
        backdrop: Option<&crate::backdrop::Backdrop>,
        workspaces: wimac_config::Workspaces,
        clock_opens: wimac_config::ClockOpens,
    ) -> Result<Self> {
        let width_px = display.bounds.width().max(1);
        let height_px = display.to_physical(BAR_HEIGHT_DIP).max(1) as u32;
        // SAFETY: class registered; all arguments valid; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                // NOACTIVATE: clicks open Windows flyouts without stealing focus.
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("WiMac bar"),
                WS_POPUP,
                display.bounds.left,
                display.bounds.top,
                width_px as i32,
                height_px as i32,
                None,
                None,
                None,
                None,
            )?
        };
        apply_dwm_style(hwnd, mode);

        let name = Arc::new(Mutex::new(String::from("WiMac bar")));
        let data = Box::into_raw(Box::new(WindowData {
            provider: BarProvider::create(hwnd, name.clone()),
            // SAFETY: no preconditions.
            owner_thread: unsafe { GetCurrentThreadId() },
            monitor: display.bounds,
            height_px: height_px as i32,
            granted: std::cell::Cell::new(None),
            zones: std::cell::RefCell::new(Vec::new()),
            clock_today: clock_opens == wimac_config::ClockOpens::Today,
        }));
        // SAFETY: `data` stays valid until `Drop` clears GWLP_USERDATA and frees it.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize) };

        // SAFETY: valid device and window; surface size is non-zero.
        let (target, surface) = unsafe {
            let target = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gfx.dcomp.CreateVisual()?;
            let surface = gfx.dcomp.CreateSurface(
                width_px,
                height_px,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // Reserve the strip so desktop icons and maximized windows sit below.
            let granted = appbar::register(hwnd, display.bounds, height_px as i32, WM_APP_APPBAR);
            if granted.is_none() {
                eprintln!("wimac-bar: could not reserve screen space; bar will overlap");
            }
            (*data).granted.set(granted);
            (target, surface)
        };
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop.and_then(|b| b.attach(hwnd).ok()),
            surface,
            width_px,
            height_px,
            dpi: display.dpi,
            palette,
            name,
            data,
            workspaces,
        })
    }

    /// Redraw the bar content. Caller must `Gfx::commit` afterwards.
    pub fn draw(&self, gfx: &Gfx, date: &str, time: &str, st: &Status) -> Result<()> {
        let desktops = crate::workspaces::snapshot()
            .filter(|d| crate::workspaces::visible(d.names.len(), self.workspaces));
        let desk_text = desktops
            .as_ref()
            .map(|d| {
                format!(
                    ", {} ({} of {})",
                    d.names[d.current.min(d.names.len() - 1)],
                    d.current + 1,
                    d.names.len()
                )
            })
            .unwrap_or_default();
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = format!(
            "WiMac bar{desk_text}, {date} {time}, {}",
            status::describe(st)
        );
        // Right to left: battery, network, volume (nearest the date first).
        let mut glyphs = Vec::new();
        if let Some((pct, charging)) = st.battery {
            glyphs.push((Zone::Battery, status::battery_glyph(pct, charging)));
        }
        glyphs.push((Zone::Network, status::network_glyph(st.network)));
        if let Some((level, muted)) = st.volume {
            glyphs.push((Zone::Volume, status::volume_glyph(level, muted)));
        }
        let icons = glyphs
            .iter()
            .map(|(z, g)| gfx.layout(&g.to_string(), &gfx.icons).map(|l| (*z, l)))
            .collect::<Result<Vec<_>>>()?;
        let p = &self.palette;
        let scale = self.dpi as f32 / 96.0;
        let (w, h) = (self.width_px as f32 / scale, self.height_px as f32 / scale);
        let (label, label_w, label_h) = gfx.layout("WiMac", &gfx.label)?;
        let (time_l, time_w, time_h) = gfx.layout(time, &gfx.regular)?;
        let (date_l, date_w, _) = gfx.layout(date, &gfx.regular)?;
        let text_y = |th: f32| ((h - th) / 2.0).round();

        let mut offset = POINT::default();
        // SAFETY: BeginDraw/EndDraw are paired; the context is used only between them.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / scale,
                offset.y as f32 / scale,
            ));
            dc.Clear(Some(&p.tint));
            let brush = |c: &D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                dc.CreateSolidColorBrush(c, None)
            };
            let (primary, secondary, hairline) = (
                brush(&p.primary)?,
                brush(&p.secondary)?,
                brush(&p.hairline)?,
            );

            // Bottom hairline: exactly one physical pixel.
            let px = 1.0 / scale;
            dc.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: h - px,
                    right: w,
                    bottom: h,
                },
                &hairline,
            );

            // WiMac mark: original 2x2 grid of rounded squares, 12 DIP.
            let (mx, my, cell, gap) = (PAD, ((h - 12.0) / 2.0).round(), 5.0, 2.0);
            for (i, alpha) in [1.0f32, 0.55, 0.55, 1.0].into_iter().enumerate() {
                let (cx, cy) = ((i % 2) as f32, (i / 2) as f32);
                let left = mx + cx * (cell + gap);
                let top = my + cy * (cell + gap);
                primary.SetOpacity(alpha);
                dc.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left,
                            top,
                            right: left + cell,
                            bottom: top + cell,
                        },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    &primary,
                );
            }
            primary.SetOpacity(1.0);

            let at = |x: f32, y: f32| Vector2 { X: x, Y: y };
            dc.DrawTextLayout(
                at(PAD + 20.0, text_y(label_h)),
                &label,
                &primary,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let time_x = w - PAD - time_w;
            dc.DrawTextLayout(
                at(time_x, text_y(time_h)),
                &time_l,
                &primary,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            dc.DrawTextLayout(
                at(time_x - 10.0 - date_w, text_y(time_h)),
                &date_l,
                &secondary,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            let _ = label_w;

            // Status icons left of the date, 16 DIP slots, 10 DIP apart.
            let date_x = time_x - 10.0 - date_w;
            let to_px = |d: f32| (d * scale).round() as i32;
            let mut zones = vec![
                (Zone::Clock, to_px(date_x - 4.0), to_px(w)),
                (Zone::Brand, 0, to_px(PAD + 20.0 + label_w + 8.0)),
            ];
            // Virtual desktops: a pill for the current one, dots for the
            // others, then "+". Each has a 22 DIP click slot.
            if let Some(d) = &desktops {
                let mut dx = PAD + 20.0 + label_w + 18.0;
                let cy = h / 2.0;
                for i in 0..d.names.len() {
                    let current = i == d.current;
                    let wdt = if current { 16.0 } else { 6.0 };
                    let b = if current { &primary } else { &secondary };
                    dc.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: dx,
                                top: cy - 3.0,
                                right: dx + wdt,
                                bottom: cy + 3.0,
                            },
                            radiusX: 3.0,
                            radiusY: 3.0,
                        },
                        b,
                    );
                    zones.push((Zone::Desktop(i), to_px(dx - 4.0), to_px(dx + wdt + 4.0)));
                    dx += wdt + 8.0;
                }
                // "+": two hairline strokes.
                let (px0, pc) = (dx + 2.0, cy);
                secondary.SetOpacity(0.8);
                dc.DrawLine(at(px0, pc), at(px0 + 8.0, pc), &secondary, 1.2, None);
                dc.DrawLine(
                    at(px0 + 4.0, pc - 4.0),
                    at(px0 + 4.0, pc + 4.0),
                    &secondary,
                    1.2,
                    None,
                );
                secondary.SetOpacity(1.0);
                zones.push((Zone::NewDesktop, to_px(px0 - 5.0), to_px(px0 + 13.0)));
            }
            let mut x = date_x - 10.0;
            for (zone, (layout, iw, ih)) in &icons {
                x -= 16.0;
                dc.DrawTextLayout(
                    at(x + (16.0 - iw) / 2.0, ((h - ih) / 2.0).round()),
                    layout,
                    &primary,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                // 5 DIP of slack on each side of the 16 DIP glyph slot.
                zones.push((*zone, to_px(x - 5.0), to_px(x + 21.0)));
                x -= 10.0;
            }
            // Module items, right to left, left of the status icons.
            let module_items = crate::module_host::items();
            for (i, item) in module_items.iter().enumerate().rev() {
                let (layout, iw, ih) = gfx.layout(&item.text, &gfx.regular)?;
                x -= iw;
                dc.DrawTextLayout(
                    at(x, ((h - ih) / 2.0).round()),
                    &layout,
                    &primary,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                zones.push((Zone::Module(i), to_px(x - 6.0), to_px(x + iw + 6.0)));
                x -= 16.0;
            }
            if let Some(data) = self.data.as_ref() {
                *data.zones.borrow_mut() = zones;
            }
            self.surface.EndDraw()?;
        }
        Ok(())
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        // SAFETY: we own the window; clearing USERDATA first ensures the wndproc
        // never sees a dangling pointer, then the provider is disconnected and the
        // box freed after the window is gone.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            appbar::unregister(self.hwnd);
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

fn apply_dwm_style(hwnd: HWND, mode: Mode) {
    let backdrop = DWMSBT_TRANSIENTWINDOW;
    let dark = BOOL::from(mode == Mode::Dark);
    let corner = DWMWCP_DONOTROUND;
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: each pointer refers to a live local of the size passed. Failures are
    // non-fatal (older builds lack the backdrop attribute).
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
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        if let Err(e) = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            size_of_val(&backdrop) as u32,
        ) {
            eprintln!("wimac-bar: system backdrop unavailable: {e}");
        }
    }
}

/// Open a Windows shell URI (Quick Settings, notification centre).
fn open_uri(uri: PCWSTR) {
    // SAFETY: static wide strings; no window owner needed.
    let r = unsafe { ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        eprintln!(
            "wimac-bar: could not open Windows flyout ({})",
            r.0 as isize
        );
    }
}

/// Is `lparam` the `"ImmersiveColorSet"` setting name (theme change)?
fn is_theme_change(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    // SAFETY: for WM_SETTINGCHANGE a non-null lParam is a NUL-terminated wide string.
    let s = unsafe { PCWSTR(lparam.0 as *const u16).to_string() };
    s.is_ok_and(|s| s == "ImmersiveColorSet")
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is either 0 or a live `WindowData` owned by the `Bar`.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowData).as_ref() };
    let post = |d: &WindowData, m: u32| {
        // SAFETY: posting to our own UI thread.
        let _ = unsafe { PostThreadMessageW(d.owner_thread, m, WPARAM(0), LPARAM(0)) };
    };
    match (msg, data) {
        (WM_GETOBJECT, Some(d)) if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA our provider for this window, as documented.
            return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) };
        }
        // Rebuilding destroys windows, so defer it to the message loop.
        (WM_DISPLAYCHANGE | WM_DPICHANGED, Some(d)) => {
            post(d, WM_APP_REBUILD);
            return LRESULT(0);
        }
        (WM_SETTINGCHANGE, Some(d)) if is_theme_change(lparam) => post(d, WM_APP_REBUILD),
        (WM_TIMECHANGE, Some(d)) => post(d, WM_APP_REDRAW),
        // AC/battery changes are broadcast to every top-level window.
        (WM_POWERBROADCAST, Some(d)) => post(d, WM_APP_STATUS),
        (WM_RBUTTONUP, Some(d)) => {
            // Right-click the clock: quick actions (timers, Focus).
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let clock = d
                .zones
                .borrow()
                .iter()
                .find(|(z, l, r)| matches!(z, Zone::Clock) && x >= *l && x < *r)
                .map(|(_, l, r)| (*l, *r));
            if let Some((l, r)) = clock {
                let mut wr = RECT::default();
                // SAFETY: valid window and out-pointer.
                let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
                let ax = (wr.left + (l + r) / 2) as u16 as isize;
                let ay = wr.bottom as u16 as isize;
                // SAFETY: posting to our own UI thread.
                let _ = unsafe {
                    PostThreadMessageW(
                        d.owner_thread,
                        crate::island::WM_APP_ISLAND_MENU,
                        WPARAM(0),
                        LPARAM(ax | (ay << 16)),
                    )
                };
            }
            return LRESULT(0);
        }
        (WM_LBUTTONUP, Some(d)) => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let hit = d
                .zones
                .borrow()
                .iter()
                .find(|(_, l, r)| x >= *l && x < *r)
                .copied();
            let open = |kind: PanelKind, l: i32, r: i32| {
                // Anchor: centre of the icon, bottom of the bar, in screen px.
                let mut wr = RECT::default();
                // SAFETY: valid window and out-pointer.
                let _ = unsafe { GetWindowRect(hwnd, &mut wr) };
                let ax = (wr.left + (l + r) / 2) as u16 as isize;
                let ay = wr.bottom as u16 as isize;
                // SAFETY: posting to our own UI thread.
                let _ = unsafe {
                    PostThreadMessageW(
                        d.owner_thread,
                        WM_APP_OPEN_PANEL,
                        WPARAM(kind as usize),
                        LPARAM(ax | (ay << 16)),
                    )
                };
            };
            match hit {
                Some((Zone::Volume, l, r)) => open(PanelKind::Volume, l, r),
                Some((Zone::Network | Zone::Battery, l, r)) => open(PanelKind::Control, l, r),
                Some((Zone::Clock, l, r)) if d.clock_today => open(PanelKind::Today, l, r),
                Some((Zone::Clock, ..)) => open_uri(w!("ms-actioncenter:")),
                Some((Zone::Module(i), ..)) => {
                    // SAFETY: posting to our own UI thread.
                    let _ = unsafe {
                        PostThreadMessageW(
                            d.owner_thread,
                            crate::module_host::WM_APP_MODULE_CLICK,
                            WPARAM(i),
                            LPARAM(0),
                        )
                    };
                }
                Some((zone @ (Zone::Desktop(_) | Zone::NewDesktop), ..)) => {
                    let to = match zone {
                        Zone::Desktop(i) => i,
                        _ => crate::workspaces::NEW_DESKTOP,
                    };
                    // SAFETY: posting to our own UI thread.
                    let _ = unsafe {
                        PostThreadMessageW(
                            d.owner_thread,
                            crate::workspaces::WM_APP_DESKTOP_GO,
                            WPARAM(to),
                            LPARAM(0),
                        )
                    };
                }
                Some((Zone::Brand, ..)) => {
                    // SAFETY: posting to our own UI thread.
                    let _ = unsafe {
                        PostThreadMessageW(
                            d.owner_thread,
                            crate::settings::WM_APP_OPEN_SETTINGS,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }
                None => {}
            }
            return LRESULT(0);
        }
        // A full-screen app opened or closed (ABN_FULLSCREENAPP = 2): tell the
        // UI thread so the dock can get out of the way.
        (WM_APP_APPBAR, Some(d)) if wparam.0 == 2 => {
            // Step out of the way of full-screen apps (games, video), and
            // back on top when they close.
            let after = if lparam.0 != 0 {
                windows::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST
            } else {
                windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST
            };
            // SAFETY: z-order change of our own window only.
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                    hwnd,
                    Some(after),
                    0,
                    0,
                    0,
                    0,
                    windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                )
            };
            // SAFETY: posting a plain message to our own UI thread.
            let _ = unsafe {
                PostThreadMessageW(
                    d.owner_thread,
                    crate::dock::WM_APP_FULLSCREEN,
                    WPARAM(0),
                    lparam,
                )
            };
            return LRESULT(0);
        }
        // Another app bar or the taskbar moved (ABN_POSCHANGED = 1): re-place.
        // Only move if the allowed strip really changed: SETPOS itself notifies
        // every app bar (us included), so reacting unconditionally would loop.
        (WM_APP_APPBAR, Some(d)) if wparam.0 == 1 => {
            if let Some(current) = d.granted.get() {
                let wanted = appbar::query(hwnd, d.monitor, d.height_px);
                if wanted != current {
                    d.granted.set(Some(appbar::place(hwnd, wanted)));
                }
            }
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
