//! One translucent bar window per display.

use std::sync::{Arc, Mutex};

use wimac_platform::DisplayInfo;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{D2D1_DRAW_TEXT_OPTIONS_NONE, ID2D1DeviceContext};
use windows::Win32::Graphics::DirectComposition::{IDCompositionSurface, IDCompositionTarget};
use windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL;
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
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LoadCursorW, PostQuitMessage, PostThreadMessageW, RegisterClassExW, SW_SHOWNOACTIVATE,
    SetWindowLongPtrW, ShowWindow, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_GETOBJECT,
    WM_KEYDOWN, WNDCLASSEXW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::Matrix3x2;

use crate::gfx::Gfx;
use crate::uia::BarProvider;

/// Thread message asking the loop to rebuild bars after a topology/DPI change.
pub const WM_APP_REBUILD: u32 = WM_APP + 1;
/// Bar height in device-independent pixels.
const BAR_HEIGHT_DIP: f32 = 28.0;
const CLASS_NAME: PCWSTR = w!("WiMacPocBar");

/// Per-window data reachable from the window procedure.
struct WindowData {
    provider: IRawElementProviderSimple,
    owner_thread: u32,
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
    surface: IDCompositionSurface,
    width_px: u32,
    height_px: u32,
    dpi: u32,
    name: Arc<Mutex<String>>,
    data: *mut WindowData,
}

impl Bar {
    /// Create a bar across the top edge of `display`.
    pub fn new(gfx: &Gfx, display: &DisplayInfo) -> Result<Self> {
        let width_px = display.bounds.width().max(1);
        let height_px = display.to_physical(BAR_HEIGHT_DIP).max(1) as u32;
        // SAFETY: class registered; all arguments valid; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                CLASS_NAME,
                w!("WiMac PoC bar"),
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
        apply_dwm_style(hwnd);

        let name = Arc::new(Mutex::new(String::from("WiMac bar")));
        let data = Box::into_raw(Box::new(WindowData {
            provider: BarProvider::create(hwnd, name.clone()),
            // SAFETY: no preconditions.
            owner_thread: unsafe { GetCurrentThreadId() },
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
            (target, surface)
        };
        Ok(Self {
            hwnd,
            _target: target,
            surface,
            width_px,
            height_px,
            dpi: display.dpi,
            name,
            data,
        })
    }

    /// Redraw the bar content. Caller must `Gfx::commit` afterwards.
    pub fn draw(&self, gfx: &Gfx, clock: &str) -> Result<()> {
        *self.name.lock().unwrap_or_else(|p| p.into_inner()) = format!("WiMac bar, {clock}");
        let scale = self.dpi as f32 / 96.0;
        let (w, h) = (self.width_px as f32 / scale, self.height_px as f32 / scale);
        let label: Vec<u16> = "WiMac".encode_utf16().collect();
        let time: Vec<u16> = clock.encode_utf16().collect();
        let mut offset = POINT::default();
        // SAFETY: BeginDraw/EndDraw are paired; the context is used only between them.
        unsafe {
            let dc: ID2D1DeviceContext = self.surface.BeginDraw(None, &mut offset)?;
            dc.SetDpi(self.dpi as f32, self.dpi as f32);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / scale,
                offset.y as f32 / scale,
            ));
            dc.Clear(Some(&D2D1_COLOR_F {
                r: 0.06,
                g: 0.06,
                b: 0.08,
                a: 0.45,
            }));
            let brush = dc.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.92,
                },
                None,
            )?;
            let rect = D2D_RECT_F {
                left: 14.0,
                top: 0.0,
                right: w - 14.0,
                bottom: h,
            };
            dc.DrawText(
                &label,
                &gfx.text_left,
                &rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            dc.DrawText(
                &time,
                &gfx.text_right,
                &rect,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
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
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

fn apply_dwm_style(hwnd: HWND) {
    let backdrop = DWMSBT_TRANSIENTWINDOW;
    let dark = BOOL(1);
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
            eprintln!("poc-render: system backdrop unavailable: {e}");
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is either 0 or a live `WindowData` owned by the `Bar`.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowData).as_ref() };
    match (msg, data) {
        (WM_GETOBJECT, Some(d)) if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA our provider for this window, as documented.
            return unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) };
        }
        (WM_DISPLAYCHANGE | WM_DPICHANGED, Some(d)) => {
            // Rebuilding destroys windows, so defer it to the message loop.
            // SAFETY: posting to our own UI thread.
            let _ =
                unsafe { PostThreadMessageW(d.owner_thread, WM_APP_REBUILD, WPARAM(0), LPARAM(0)) };
            return LRESULT(0);
        }
        (WM_KEYDOWN, _) if wparam.0 == usize::from(VK_ESCAPE.0) => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        (WM_CLOSE, _) => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: default handling for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
