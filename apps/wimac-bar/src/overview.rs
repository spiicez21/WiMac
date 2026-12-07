//! Desktop overview (M6 slice 2): every virtual desktop as a card with the
//! icons of the apps open on it. Win+Alt+Tab opens it; arrows or a click
//! choose, Enter or the click switches, Esc or clicking away closes.
//!
//! Window-to-desktop mapping uses the documented `IVirtualDesktopManager`
//! (`GetWindowDesktopId`). Windows on other desktops are cloaked by the shell
//! (`DWM_CLOAKED_SHELL`), so the enumeration here keeps those, unlike the
//! dock's, which only wants windows on the current desktop. Nothing is
//! polled: the list is gathered once when the overview opens.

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
    DWMWA_CLOAKED, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Imaging::IWICBitmapSource;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UIA_AutomationFocusChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, GW_OWNER, GWL_EXSTYLE,
    GWLP_USERDATA, GetWindow, GetWindowLongPtrW, GetWindowLongW, GetWindowTextLengthW,
    GetWindowThreadProcessId, IDC_ARROW, IsWindowVisible, LoadCursorW, PostThreadMessageW,
    RegisterClassExW, SW_SHOW, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WNDCLASSEXW,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::icons::Icons;
use crate::theme::Mode;
use crate::uia::BarProvider;

/// Thread message: the overview wants to close.
pub const WM_APP_OVERVIEW_CLOSE: u32 = WM_APP + 23;
const CLASS_NAME: PCWSTR = w!("WiMacOverview");

const PAD: f32 = 24.0;
const GAP: f32 = 16.0;
const CARD_W: f32 = 220.0;
const CARD_H: f32 = 150.0;
const ICON: f32 = 32.0;
const ICON_GAP: f32 = 10.0;
/// Most icons per card (4 × 2).
pub const MAX_ICONS: usize = 8;
/// `DWM_CLOAKED_SHELL`: cloaked by the shell, e.g. on another desktop.
const CLOAKED_SHELL: u32 = 2;

/// Pure: card width that fits `n` cards into `max_w` DIPs (never wider than
/// `CARD_W`, never narrower than 120).
pub fn card_width(n: usize, max_w: f32) -> f32 {
    let n = n.max(1) as f32;
    ((max_w - 2.0 * PAD - (n - 1.0) * GAP) / n).clamp(120.0, CARD_W)
}

/// Pure: overview size for `n` cards of width `cw`.
pub fn size(n: usize, cw: f32) -> (f32, f32) {
    let n = n.max(1) as f32;
    (2.0 * PAD + n * cw + (n - 1.0) * GAP, 2.0 * PAD + CARD_H)
}

/// Pure: card under `x` (DIPs), if any.
pub fn card_at(x: f32, y: f32, n: usize, cw: f32) -> Option<usize> {
    if !(PAD..PAD + CARD_H).contains(&y) {
        return None;
    }
    let rel = x - PAD;
    if rel < 0.0 {
        return None;
    }
    let i = (rel / (cw + GAP)).floor() as usize;
    (i < n && rel - i as f32 * (cw + GAP) < cw).then_some(i)
}

/// Pure: GUID fields as the 16 bytes Explorer stores in the registry.
pub fn guid_bytes(g: &windows_core::GUID) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&g.data1.to_le_bytes());
    b[4..6].copy_from_slice(&g.data2.to_le_bytes());
    b[6..8].copy_from_slice(&g.data3.to_le_bytes());
    b[8..16].copy_from_slice(&g.data4);
    b
}

struct Collected {
    windows: Vec<HWND>,
}

unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` points to the `Collected` owned by `apps_by_desktop`
    // for the duration of the synchronous EnumWindows call.
    let out = unsafe { &mut *(data.0 as *mut Collected) };
    // SAFETY: read-only queries on a window handle from EnumWindows.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool()
            || GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid())
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
            || GetWindowTextLengthW(hwnd) == 0
        {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            size_of::<u32>() as u32,
        );
        // Keep uncloaked windows and windows the shell hides on other desktops.
        if cloaked == 0 || cloaked == CLOAKED_SHELL {
            out.windows.push(hwnd);
        }
    }
    BOOL(1)
}

/// App executable paths per desktop (in `ids` order), de-duplicated.
fn apps_by_desktop(ids: &[[u8; 16]]) -> Vec<Vec<String>> {
    let mut per: Vec<Vec<String>> = vec![Vec::new(); ids.len()];
    // SAFETY: in-process COM object on this (STA) UI thread.
    let Ok(vdm) = (unsafe {
        CoCreateInstance::<_, IVirtualDesktopManager>(&VirtualDesktopManager, None, CLSCTX_ALL)
    }) else {
        return per;
    };
    let mut c = Collected {
        windows: Vec::new(),
    };
    // SAFETY: the callback only uses `c` during this synchronous call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut c as *mut _ as isize)) };
    let self_pid = std::process::id();
    for hwnd in c.windows {
        // SAFETY: documented query; fails harmlessly for windows that vanished.
        let Ok(id) = (unsafe { vdm.GetWindowDesktopId(hwnd) }) else {
            continue;
        };
        let Some(i) = ids.iter().position(|d| *d == guid_bytes(&id)) else {
            continue;
        };
        let mut pid = 0u32;
        // SAFETY: valid out-pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == self_pid {
            continue;
        }
        if let Some(path) = crate::audio::process_path(pid)
            && !per[i].iter().any(|p| p.eq_ignore_ascii_case(&path))
            && !path
                .to_ascii_lowercase()
                .ends_with("\\applicationframehost.exe")
        {
            per[i].push(path);
        }
    }
    per
}

struct OverviewData {
    gfx: Rc<Gfx>,
    icons: Rc<Icons>,
    surface: IDCompositionSurface,
    dpi: u32,
    dark: bool,
    glass: bool,
    accent: D2D1_COLOR_F,
    names: Vec<String>,
    current: usize,
    apps: Vec<Vec<String>>,
    card_w: f32,
    selected: Cell<usize>,
    icon_cache: RefCell<HashMap<String, Option<IWICBitmapSource>>>,
    owner_thread: u32,
    closing: Cell<bool>,
    name: Arc<Mutex<String>>,
    provider: IRawElementProviderSimple,
}

impl OverviewData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn close(&self) {
        if !self.closing.replace(true) {
            // SAFETY: plain message to our own UI thread.
            let _ = unsafe {
                PostThreadMessageW(
                    self.owner_thread,
                    WM_APP_OVERVIEW_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    fn choose(&self) {
        let i = self.selected.get();
        self.close();
        if i != self.current
            && let Err(text) = crate::workspaces::go(i)
        {
            crate::notice::report(text);
        }
    }

    fn announce(&self) {
        let i = self.selected.get();
        let n = self.apps.get(i).map(Vec::len).unwrap_or(0);
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = format!(
            "Desktops: {}, {} of {}, {n} app{}{}",
            self.names.get(i).cloned().unwrap_or_default(),
            i + 1,
            self.names.len(),
            if n == 1 { "" } else { "s" },
            if i == self.current { ", current" } else { "" }
        );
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

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let n = self.names.len();
        let (w, h) = size(n, self.card_w);
        let rgba = |hex: u32, a: f32| D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        };
        let fill_a = if self.glass { 0.82 } else { 1.0 };
        let (fill, stroke, text, secondary, card) = if self.dark {
            (
                rgba(0x2C2C2C, fill_a),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 1.0),
                rgba(0xFFFFFF, 0.65),
                rgba(0xFFFFFF, 0.06),
            )
        } else {
            (
                rgba(0xF9F9F9, fill_a),
                rgba(0x000000, 0.06),
                rgba(0x000000, 0.9),
                rgba(0x000000, 0.6),
                rgba(0xFFFFFF, 0.7),
            )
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
            let (text_b, sec_b, stroke_b, card_b) = (
                dc.CreateSolidColorBrush(&text, None)?,
                dc.CreateSolidColorBrush(&secondary, None)?,
                dc.CreateSolidColorBrush(&stroke, None)?,
                dc.CreateSolidColorBrush(&card, None)?,
            );
            let accent_b = dc.CreateSolidColorBrush(&self.accent, None)?;
            dc.FillRoundedRectangle(
                &rr(0.0, 0.0, w, h, 12.0),
                &dc.CreateSolidColorBrush(&fill, None)?,
            );
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half, 12.0),
                &stroke_b,
                1.0 / s,
                None,
            );

            for i in 0..n {
                let x = PAD + i as f32 * (self.card_w + GAP);
                let (l, t, r, b) = (x, PAD, x + self.card_w, PAD + CARD_H);
                dc.FillRoundedRectangle(&rr(l, t, r, b, 10.0), &card_b);
                if i == self.selected.get() {
                    dc.DrawRoundedRectangle(
                        &rr(l + 1.0, t + 1.0, r - 1.0, b - 1.0, 10.0),
                        &accent_b,
                        2.0,
                        None,
                    );
                } else {
                    dc.DrawRoundedRectangle(&rr(l, t, r, b, 10.0), &stroke_b, 1.0, None);
                }
                // Title: name, with a dot for the current desktop.
                let mut tx = l + 14.0;
                if i == self.current {
                    dc.FillEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: at(tx + 3.0, t + 22.0),
                            radiusX: 3.5,
                            radiusY: 3.5,
                        },
                        &accent_b,
                    );
                    tx += 12.0;
                }
                dc.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: l,
                        top: t,
                        right: r - 10.0,
                        bottom: b,
                    },
                    Default::default(),
                );
                let (nl, _, nh) = g.layout(&self.names[i], &g.label)?;
                dc.DrawTextLayout(
                    at(tx, t + 22.0 - nh / 2.0),
                    &nl,
                    &text_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                dc.PopAxisAlignedClip();
                // App icons: up to 4 × 2, then "+N".
                let apps = &self.apps[i];
                if apps.is_empty() {
                    let (el, ew, eh) = g.layout("No windows", &g.regular)?;
                    dc.DrawTextLayout(
                        at((l + r - ew) / 2.0, t + 88.0 - eh / 2.0),
                        &el,
                        &sec_b,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
                let per_row = (((self.card_w - 28.0 + ICON_GAP) / (ICON + ICON_GAP)).floor()
                    as usize)
                    .clamp(1, 4);
                let shown = apps.len().min(per_row * 2);
                for (k, path) in apps.iter().take(shown).enumerate() {
                    let (cx, cy) = ((k % per_row) as f32, (k / per_row) as f32);
                    let ix = l + 14.0 + cx * (ICON + ICON_GAP);
                    let iy = t + 46.0 + cy * (ICON + ICON_GAP);
                    let rect = D2D_RECT_F {
                        left: ix,
                        top: iy,
                        right: ix + ICON,
                        bottom: iy + ICON,
                    };
                    if let Some(bmp) = self
                        .icon(path)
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
                }
                if apps.len() > shown {
                    let (ml, mw, _) = g.layout(&format!("+{}", apps.len() - shown), &g.regular)?;
                    dc.DrawTextLayout(
                        at(r - 14.0 - mw, b - 26.0),
                        &ml,
                        &sec_b,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
                // Number hint: press 1-9 to jump.
                if i < 9 {
                    let (hl, _, _) = g.layout(&(i + 1).to_string(), &g.regular)?;
                    dc.DrawTextLayout(
                        at(l + 14.0, b - 26.0),
                        &hl,
                        &sec_b,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }
}

/// Register the overview window class once per process.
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

/// An open overview. Dropping it destroys the window.
pub struct Overview {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual2,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut OverviewData,
}

impl Overview {
    /// Open centred on `display`; `None` when there are no desktops to show.
    pub fn open(
        gfx: Rc<Gfx>,
        icons: Rc<Icons>,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        mode: Mode,
        owner_thread: u32,
    ) -> Option<Result<Self>> {
        crate::workspaces::refresh();
        let d = crate::workspaces::snapshot()?;
        let apps = apps_by_desktop(&d.ids);
        Some(Self::create(
            gfx,
            icons,
            backdrop,
            display,
            mode,
            owner_thread,
            d,
            apps,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        gfx: Rc<Gfx>,
        icons: Rc<Icons>,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        mode: Mode,
        owner_thread: u32,
        d: crate::workspaces::Desktops,
        apps: Vec<Vec<String>>,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let work = display.work_area;
        let max_w = (work.right - work.left) as f32 / s - 40.0;
        let cw = card_width(d.names.len(), max_w);
        let (w, h) = size(d.names.len(), cw);
        let px = ((w * s).round() as i32, (h * s).round() as i32);
        let x = work.left + (work.right - work.left - px.0) / 2;
        let y = work.top + (work.bottom - work.top - px.1) / 3;
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("Desktops"),
                WS_POPUP,
                x,
                y,
                px.0,
                px.1,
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
            let target = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let visual = gfx.dcomp.CreateVisual()?;
            let surface = gfx.dcomp.CreateSurface(
                px.0 as u32,
                px.1 as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            (target, visual, surface)
        };
        let backdrop_target = backdrop.and_then(|b| b.attach(hwnd).ok());
        let name = Arc::new(Mutex::new(String::from("Desktops")));
        let current = d.current.min(d.names.len().saturating_sub(1));
        let data = Box::into_raw(Box::new(OverviewData {
            gfx,
            icons,
            surface,
            dpi: display.dpi,
            dark: mode == Mode::Dark,
            glass: backdrop_target.is_some(),
            accent: crate::panel::system_accent(),
            names: d.names,
            current,
            apps,
            card_w: cw,
            selected: Cell::new(current),
            icon_cache: RefCell::new(HashMap::new()),
            owner_thread,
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
            (*data).announce();
        }
        Ok(Self {
            hwnd,
            _target: target,
            _visual: visual,
            _backdrop: backdrop_target,
            data,
        })
    }
}

impl Drop for Overview {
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
    // SAFETY: USERDATA is 0 or a live OverviewData owned by the Overview.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const OverviewData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let point = || {
        (
            (lparam.0 & 0xFFFF) as i16 as f32 / d.scale(),
            ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / d.scale(),
        )
    };
    let n = d.names.len();
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            d.close();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let cur = d.selected.get();
            let select = |i: usize| {
                d.selected.set(i);
                let _ = d.draw();
                d.announce();
            };
            if vk == VK_ESCAPE.0 {
                d.close();
            } else if vk == VK_RETURN.0 {
                d.choose();
            } else if vk == VK_RIGHT.0 && n > 0 {
                select((cur + 1) % n);
            } else if vk == VK_LEFT.0 && n > 0 {
                select((cur + n - 1) % n);
            } else if (0x31..=0x39).contains(&vk) && ((vk - 0x31) as usize) < n {
                d.selected.set((vk - 0x31) as usize);
                d.choose();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let (x, y) = point();
            if let Some(i) = card_at(x, y, n, d.card_w)
                && d.selected.replace(i) != i
            {
                let _ = d.draw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = point();
            match card_at(x, y, n, d.card_w) {
                Some(i) => {
                    d.selected.set(i);
                    d.choose();
                }
                None => d.close(),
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
    fn cards_shrink_to_fit_but_not_too_far() {
        assert_eq!(card_width(3, 2000.0), CARD_W);
        let w = card_width(10, 1200.0);
        assert!(w < CARD_W && w >= 120.0);
        let (total, _) = size(10, w);
        assert!(total <= 1200.0 + 1e-3 || w == 120.0);
    }

    #[test]
    fn hits_land_on_cards_not_gaps() {
        let cw = CARD_W;
        assert_eq!(card_at(PAD + 1.0, PAD + 10.0, 3, cw), Some(0));
        assert_eq!(
            card_at(PAD + cw + GAP / 2.0, PAD + 10.0, 3, cw),
            None,
            "gap"
        );
        assert_eq!(card_at(PAD + cw + GAP + 1.0, PAD + 10.0, 3, cw), Some(1));
        assert_eq!(card_at(PAD + 1.0, 2.0, 3, cw), None, "above the cards");
        assert_eq!(
            card_at(PAD + 3.0 * (cw + GAP), PAD + 10.0, 3, cw),
            None,
            "past the last"
        );
    }

    #[test]
    fn guid_bytes_match_the_registry_layout() {
        let g = windows_core::GUID::from_u128(0x6C8A9520_DE91_4952_AF2D_924C6BF7F72D);
        assert_eq!(
            guid_bytes(&g),
            [
                0x20, 0x95, 0x8A, 0x6C, 0x91, 0xDE, 0x52, 0x49, 0xAF, 0x2D, 0x92, 0x4C, 0x6B, 0xF7,
                0xF7, 0x2D
            ]
        );
    }
}
