//! Minimal UI Automation provider so screen readers can see the bar.
//!
//! This sizes the accessibility cost of custom-drawn surfaces (see the M0 report).

use std::sync::{Arc, Mutex};

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR, VT_I4,
};
use windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
    ProviderOptions_ServerSideProvider, UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID, UIA_PaneControlTypeId,
    UiaHostProviderFromHwnd,
};
use windows_core::{BSTR, Error, IUnknown, Result, implement};

/// Server-side provider exposing the bar as a named pane.
#[implement(IRawElementProviderSimple)]
pub struct BarProvider {
    /// Window handle stored as an integer so the provider stays `Send`.
    hwnd: isize,
    /// Accessible name, updated whenever the bar redraws.
    name: Arc<Mutex<String>>,
}

impl BarProvider {
    /// Wrap a window and its shared accessible name as a COM provider.
    pub fn create(hwnd: HWND, name: Arc<Mutex<String>>) -> IRawElementProviderSimple {
        Self {
            hwnd: hwnd.0 as isize,
            name,
        }
        .into()
    }
}

impl IRawElementProviderSimple_Impl for BarProvider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
        // No control patterns; UIA treats an empty S_OK result as "unsupported".
        Err(Error::empty())
    }

    fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let value = if property == UIA_NamePropertyId {
            let name = self.name.lock().unwrap_or_else(|p| p.into_inner()).clone();
            bstr_variant(name)
        } else if property == UIA_ControlTypePropertyId {
            variant(
                VT_I4,
                VARIANT_0_0_0 {
                    lVal: UIA_PaneControlTypeId.0,
                },
            )
        } else if property == UIA_ClassNamePropertyId {
            bstr_variant("WiMacPocBar".into())
        } else {
            // VT_EMPTY tells UIA to fall back to the host provider's value.
            VARIANT::default()
        };
        Ok(value)
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        // SAFETY: the handle belongs to a live bar window; the bar disconnects
        // the provider before destroying the window.
        unsafe { UiaHostProviderFromHwnd(HWND(self.hwnd as *mut _)) }
    }
}

/// Build a raw VARIANT. Ownership of any BSTR passes to the caller (UIA frees it).
fn variant(vt: VARENUM, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    }
}

fn bstr_variant(text: String) -> VARIANT {
    variant(
        VT_BSTR,
        VARIANT_0_0_0 {
            bstrVal: ManuallyDrop::new(BSTR::from(text)),
        },
    )
}
