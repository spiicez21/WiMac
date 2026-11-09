//! Frosted-glass backdrop for the bar and panels.
//!
//! The DWM system backdrop only renders while a window is active, which a bar
//! never is (see docs/M2_PLAN.md). Instead, each window gets a bottom
//! Windows.UI.Composition layer filled with `HostBackdropBrush` — the system's
//! blurred view of what is behind the window, the same layer Acrylic uses —
//! attached through the documented `ICompositorDesktopInterop`. The existing
//! DirectComposition content stays on the topmost layer and draws a
//! semi-transparent tint over it.
//!
//! Honours the Windows "Transparency effects" setting: when it is off, no
//! backdrop is attached and callers draw opaque fills.

use windows::System::DispatcherQueueController;
use windows::UI::Composition::Compositor;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
};
use windows_core::{Interface, Result, w};
use windows_numerics::Vector2;

/// Whether Windows "Transparency effects" is on (read only; default on).
pub fn transparency_enabled() -> bool {
    let mut v: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: valid out-pointers to a u32 and its size; static names; read only.
    let _ = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    v != 0
}

/// One compositor per UI thread, shared by every bar and panel window.
pub struct Backdrop {
    compositor: Compositor,
    _queue: DispatcherQueueController,
}

impl Backdrop {
    /// Create the compositor on the current (UI) thread. Returns `None` when
    /// transparency is disabled or composition is unavailable.
    pub fn new() -> Option<Self> {
        if !transparency_enabled() {
            return None;
        }
        let options = DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            // COM is already initialised (STA) on this thread by the caller.
            apartmentType: DQTAT_COM_NONE,
        };
        // SAFETY: called once on the UI thread; the controller is kept alive
        // in `Self` for as long as the compositor is used.
        let queue = unsafe { CreateDispatcherQueueController(options) }.ok()?;
        let compositor = Compositor::new().ok()?;
        Some(Self {
            compositor,
            _queue: queue,
        })
    }

    /// Put a blurred-backdrop layer *behind* the window's DirectComposition
    /// content. Keep the returned target alive for the window's lifetime.
    pub fn attach(&self, hwnd: HWND) -> Result<DesktopWindowTarget> {
        let interop: ICompositorDesktopInterop = self.compositor.cast()?;
        // SAFETY: `hwnd` is a live window owned by this thread; `false` makes
        // this the bottom (non-topmost) target, under our DComp target.
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let sprite = self.compositor.CreateSpriteVisual()?;
        sprite.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        sprite.SetBrush(&self.compositor.CreateHostBackdropBrush()?)?;
        target.SetRoot(&sprite)?;
        Ok(target)
    }
}
