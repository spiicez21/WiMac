//! Short, non-blocking notices (e.g. "Couldn't open Notepad") shown under the
//! bar in the top-right corner. They never take focus, dismiss on click, and
//! disappear after [`DISMISS_MS`] via a one-shot timer.
//!
//! Native Windows toasts would need an AppUserModelID shortcut registered for
//! this unpackaged app, which belongs to the installer (M5).
//!
//! Launch failures are queued per UI thread by [`report`] and shown by the
//! main loop on [`WM_APP_NOTICE`]: a thread-local queue keeps the message
//! payload off the Win32 message (which only carries integers).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use wimac_platform::DisplayInfo;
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
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, UIA_LiveRegionChangedEventId, UiaRaiseAutomationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    KillTimer, LoadCursorW, PostThreadMessageW, RegisterClassExW, SW_SHOWNOACTIVATE, SetTimer,
    SetWindowLongPtrW, ShowWindow, WM_APP, WM_GETOBJECT, WM_LBUTTONUP, WM_TIMER, WNDCLASSEXW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_core::{BOOL, PCWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

use crate::backdrop::Backdrop;
use crate::gfx::Gfx;
use crate::theme::Mode;
use crate::uia::BarProvider;

/// Thread message: a notice was queued with [`report`].
pub const WM_APP_NOTICE: u32 = WM_APP + 12;
/// Thread message: the current notice should close.
pub const WM_APP_NOTICE_CLOSE: u32 = WM_APP + 13;
/// How long a notice stays up.
pub const DISMISS_MS: u32 = 5000;
const CLASS_NAME: PCWSTR = w!("WiMacNotice");
const DISMISS_TIMER: usize = 1;
const GLYPH_WARNING: char = '\u{E7BA}';
const H: f32 = 48.0;
const PAD: f32 = 14.0;
const MARGIN: f32 = 12.0;

thread_local! {
    /// Notices waiting to be shown on this UI thread.
    static QUEUE: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

/// Queue a notice for this UI thread and wake the main loop.
pub fn report(text: String) {
    QUEUE.with(|q| q.borrow_mut().push_back(text));
    // SAFETY: plain message to the current thread's own queue.
    let _ =
        unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP_NOTICE, WPARAM(0), LPARAM(0)) };
}

/// Take the next queued notice, if any.
pub fn next() -> Option<String> {
    QUEUE.with(|q| q.borrow_mut().pop_front())
}

/// Pure: user-facing reason for a `ShellExecuteW` result code (<= 32).
pub fn launch_error_reason(code: isize) -> &'static str {
    match code {
        0 | 8 => "Windows is low on memory",
        2 => "the file wasn't found",
        3 => "the folder wasn't found",
        5 => "access was denied",
        11 => "the program file is damaged",
        26 => "the file is in use",
        27 | 31 => "no app is set to open it",
        28..=30 => "Windows couldn't start it",
        32 => "a required component wasn't found",
        _ => "something went wrong",
    }
}

/// Pure: the notice text for a failed launch.
pub fn launch_error_text(name: &str, code: isize) -> String {
    format!("Couldn't open {name}: {}.", launch_error_reason(code))
}

struct NoticeData {
    gfx: Rc<Gfx>,
    surface: IDCompositionSurface,
    dpi: u32,
    dark: bool,
    glass: bool,
    text: String,
    width: f32,
    owner_thread: u32,
    provider: IRawElementProviderSimple,
}

impl NoticeData {
    fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }

    fn draw(&self) -> Result<()> {
        let s = self.scale();
        let g = &self.gfx;
        let rgba = |hex: u32, a: f32| D2D1_COLOR_F {
            r: ((hex >> 16) & 0xFF) as f32 / 255.0,
            g: ((hex >> 8) & 0xFF) as f32 / 255.0,
            b: (hex & 0xFF) as f32 / 255.0,
            a,
        };
        let fill_a = if self.glass { 0.85 } else { 1.0 };
        let (fill, stroke, text) = if self.dark {
            (
                rgba(0x2C2C2C, fill_a),
                rgba(0xFFFFFF, 0.08),
                rgba(0xFFFFFF, 1.0),
            )
        } else {
            (
                rgba(0xF9F9F9, fill_a),
                rgba(0x000000, 0.06),
                rgba(0x000000, 0.9),
            )
        };
        // Windows' caution colour, readable on both themes.
        let caution = rgba(0xFCE100, 1.0);
        let (tl, _, th) = g.layout(&self.text, &g.regular)?;
        let (gl, _, gh) = g.layout(&GLYPH_WARNING.to_string(), &g.icons)?;
        let (w, h) = (self.width, H);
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
            let rr = |l: f32, t: f32, r: f32, b: f32| D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: l,
                    top: t,
                    right: r,
                    bottom: b,
                },
                radiusX: 8.0,
                radiusY: 8.0,
            };
            let half = 0.5 / s;
            dc.FillRoundedRectangle(&rr(0.0, 0.0, w, h), &dc.CreateSolidColorBrush(&fill, None)?);
            dc.DrawRoundedRectangle(
                &rr(half, half, w - half, h - half),
                &dc.CreateSolidColorBrush(&stroke, None)?,
                1.0 / s,
                None,
            );
            let glyph_b = if self.dark {
                caution
            } else {
                rgba(0x9D5D00, 1.0)
            };
            dc.DrawTextLayout(
                Vector2 {
                    X: PAD,
                    Y: (h - gh) / 2.0,
                },
                &gl,
                &dc.CreateSolidColorBrush(&glyph_b, None)?,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            dc.DrawTextLayout(
                Vector2 {
                    X: PAD + 26.0,
                    Y: (h - th) / 2.0,
                },
                &tl,
                &dc.CreateSolidColorBrush(&text, None)?,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            self.surface.EndDraw()?;
        }
        self.gfx.commit()
    }
}

/// Register the notice window class once per process.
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

/// A visible notice. Dropping it destroys the window.
pub struct Notice {
    hwnd: HWND,
    _target: IDCompositionTarget,
    _backdrop: Option<windows::UI::Composition::Desktop::DesktopWindowTarget>,
    data: *mut NoticeData,
}

impl Notice {
    /// Show `text` in the top-right corner of `display`, under the bar.
    pub fn show(
        gfx: Rc<Gfx>,
        backdrop: Option<&Backdrop>,
        display: &DisplayInfo,
        mode: Mode,
        text: String,
    ) -> Result<Self> {
        let s = display.scale_factor();
        let text_w = gfx
            .layout(&text, &gfx.regular)
            .map(|l| l.1)
            .unwrap_or(200.0);
        let width = (PAD + 26.0 + text_w + PAD).min(480.0);
        let size = ((width * s).round() as i32, (H * s).round() as i32);
        let m = display.to_physical(MARGIN);
        let x = display.work_area.right - m - size.0;
        let y = display.work_area.top + m;
        // SAFETY: class registered; valid arguments; no create params.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("WiMac notice"),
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
        let name = Arc::new(Mutex::new(text.clone()));
        let data = Box::into_raw(Box::new(NoticeData {
            gfx,
            surface,
            dpi: display.dpi,
            dark: mode == Mode::Dark,
            glass: backdrop_target.is_some(),
            text,
            width,
            // SAFETY: no preconditions.
            owner_thread: unsafe { GetCurrentThreadId() },
            provider: BarProvider::create(hwnd, name),
        }));
        // SAFETY: `data` lives until Drop clears USERDATA and frees it.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize);
            (*data).draw()?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetTimer(Some(hwnd), DISMISS_TIMER, DISMISS_MS, None);
            // Screen readers announce live-region changes without focus moving.
            let _ = UiaRaiseAutomationEvent(&(*data).provider, UIA_LiveRegionChangedEventId);
        }
        Ok(Self {
            hwnd,
            _target: target,
            _backdrop: backdrop_target,
            data,
        })
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        // SAFETY: clear USERDATA before destroying so the wndproc never sees a
        // dangling pointer; disconnect UIA; free the data last.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = KillTimer(Some(self.hwnd), DISMISS_TIMER);
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.data));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: USERDATA is 0 or a live NoticeData owned by the Notice.
    let data = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const NoticeData).as_ref() };
    let Some(d) = data else {
        // SAFETY: default handling before the data is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    let close = || {
        // SAFETY: plain message to our own UI thread.
        let _ = unsafe {
            PostThreadMessageW(
                d.owner_thread,
                WM_APP_NOTICE_CLOSE,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            )
        };
    };
    match msg {
        WM_GETOBJECT if lparam.0 as i32 == UiaRootObjectId => {
            // SAFETY: handing UIA this window's provider, as documented.
            unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &d.provider) }
        }
        WM_TIMER if wparam.0 == DISMISS_TIMER => {
            close();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            close();
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl Notice {
    /// Whether this notice owns the window a close request came from.
    pub fn is(&self, hwnd_value: usize) -> bool {
        self.hwnd.0 as usize == hwnd_value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_are_human_readable() {
        assert_eq!(launch_error_reason(2), "the file wasn't found");
        assert_eq!(launch_error_reason(5), "access was denied");
        assert_eq!(launch_error_reason(31), "no app is set to open it");
        assert_eq!(launch_error_reason(999), "something went wrong");
        assert_eq!(
            launch_error_text("Notepad", 2),
            "Couldn't open Notepad: the file wasn't found."
        );
    }

    #[test]
    fn queue_is_fifo_per_thread() {
        QUEUE.with(|q| q.borrow_mut().clear());
        QUEUE.with(|q| q.borrow_mut().push_back("a".into()));
        QUEUE.with(|q| q.borrow_mut().push_back("b".into()));
        assert_eq!(next().as_deref(), Some("a"));
        assert_eq!(next().as_deref(), Some("b"));
        assert_eq!(next(), None);
    }
}
