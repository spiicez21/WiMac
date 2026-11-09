//! Display enumeration via `EnumDisplayMonitors` and `GetDpiForMonitor`.

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::core::BOOL;

use crate::PlatformError;
use crate::display::{BASE_DPI, DisplayInfo, DisplayProvider, Rect, sort_displays};

/// `MONITORINFOF_PRIMARY` from WinUser.h.
const MONITORINFOF_PRIMARY: u32 = 1;

/// Opt the process into per-monitor-v2 DPI awareness.
///
/// Must run before any window is created. Returns `false` if awareness was
/// already set (for example by the application manifest), which is not an error.
pub fn enable_per_monitor_dpi_awareness() -> bool {
    // SAFETY: passes a constant awareness context; no pointers are involved.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() }
}

/// [`DisplayProvider`] backed by Win32 monitor APIs.
///
/// Values are physical pixels. Call [`enable_per_monitor_dpi_awareness`] first,
/// otherwise Windows reports virtualized coordinates and 96 DPI.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32DisplayProvider;

impl DisplayProvider for Win32DisplayProvider {
    fn displays(&self) -> Result<Vec<DisplayInfo>, PlatformError> {
        let mut out: Vec<DisplayInfo> = Vec::new();
        // SAFETY: the LPARAM carries a pointer to `out`, which outlives this
        // synchronous call; only `enum_proc` dereferences it, on this thread.
        let ok = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(enum_proc),
                LPARAM(&mut out as *mut Vec<DisplayInfo> as isize),
            )
        };
        if !ok.as_bool() {
            return Err(PlatformError::Api {
                api: "EnumDisplayMonitors",
                code: 0,
            });
        }
        if out.is_empty() {
            return Err(PlatformError::NoDisplays);
        }
        sort_displays(&mut out);
        Ok(out)
    }
}

unsafe extern "system" fn enum_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<DisplayInfo>` passed by `displays()`,
    // valid and exclusively borrowed for the duration of enumeration.
    let out = unsafe { &mut *(data.0 as *mut Vec<DisplayInfo>) };
    if let Some(info) = query_monitor(monitor) {
        out.push(info);
    }
    // Continue enumeration even if one monitor could not be queried.
    true.into()
}

fn query_monitor(monitor: HMONITOR) -> Option<DisplayInfo> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `mi` is a correctly sized MONITORINFOEXW, and cbSize tells the
    // API that it may write the extended structure.
    let ok =
        unsafe { GetMonitorInfoW(monitor, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) };
    if !ok.as_bool() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: valid monitor handle from enumeration and valid out-pointers.
    let dpi_result =
        unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let dpi = match dpi_result {
        Ok(()) if dpi_x > 0 => dpi_x,
        _ => BASE_DPI,
    };
    let len = mi
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(mi.szDevice.len());
    Some(DisplayInfo {
        device_name: String::from_utf16_lossy(&mi.szDevice[..len]),
        bounds: to_rect(mi.monitorInfo.rcMonitor),
        work_area: to_rect(mi.monitorInfo.rcWork),
        dpi,
        is_primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

fn to_rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
