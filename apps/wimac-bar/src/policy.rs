//! Switching the default audio device.
//!
//! **Undocumented API (ADR-011).** Windows has no public API for setting the
//! default endpoint. This module uses the `IPolicyConfig` COM interface that
//! Windows' own Sound settings use, as do tools such as EarTrumpet and
//! SoundSwitch. It is isolated here so a Windows update that changes it only
//! affects this file; every failure is reported to the caller, which falls back
//! to opening Windows Sound settings.

use windows_core::GUID;

pub use ffi::set_default_device;

/// `CPolicyConfigClient` coclass.
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// The interface declaration. COM method names must match the vtable order and
/// mirror the Windows SDK's PascalCase, hence the lint allowance.
#[allow(non_snake_case)]
mod ffi {
    use std::ffi::c_void;

    use windows::Win32::Media::Audio::{ERole, eCommunications, eConsole, eMultimedia};
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows_core::{HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR, interface};

    use super::CLSID_POLICY_CONFIG_CLIENT;

    /// `IPolicyConfig` (Windows 7 and later). Only `SetDefaultEndpoint` is
    /// called; the earlier methods exist solely to keep the vtable layout.
    #[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
    pub unsafe trait IPolicyConfig: IUnknown {
        fn GetMixFormat(&self, id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
        fn GetDeviceFormat(&self, id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
        fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
        fn SetDeviceFormat(&self, id: PCWSTR, endpoint: *mut c_void, mix: *mut c_void) -> HRESULT;
        fn GetProcessingPeriod(
            &self,
            id: PCWSTR,
            default: i32,
            a: *mut i64,
            b: *mut i64,
        ) -> HRESULT;
        fn SetProcessingPeriod(&self, id: PCWSTR, period: *mut i64) -> HRESULT;
        fn GetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        fn SetShareMode(&self, id: PCWSTR, mode: *mut c_void) -> HRESULT;
        fn GetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
        fn SetPropertyValue(&self, id: PCWSTR, key: *const c_void, value: *mut c_void) -> HRESULT;
        fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
        fn SetEndpointVisibility(&self, id: PCWSTR, visible: i32) -> HRESULT;
    }

    /// Make `device_id` the default device for every role (console, multimedia,
    /// communications), matching what Windows Sound settings does.
    pub fn set_default_device(device_id: &str) -> windows_core::Result<()> {
        let id = HSTRING::from(device_id);
        // SAFETY: COM is initialised on this thread; `id` outlives each call; the
        // interface pointer comes from CoCreateInstance and is released on drop.
        unsafe {
            let policy: IPolicyConfig =
                CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)?;
            for role in [eConsole, eMultimedia, eCommunications] {
                policy.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role).ok()?;
            }
        }
        Ok(())
    }
}
