//! Application icons for the mixer: extracted from the executable with the
//! documented `SHDefExtractIconW` and converted with WIC into a premultiplied
//! BGRA bitmap Direct2D can draw.

use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::SHDefExtractIconW;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows_core::{HSTRING, Interface};

/// Icon loader holding one WIC factory. Create on the UI thread after COM init.
pub struct Icons {
    wic: IWICImagingFactory,
}

impl Icons {
    /// Create the WIC factory.
    pub fn new() -> windows_core::Result<Self> {
        // SAFETY: COM is initialised on this thread by the caller.
        let wic =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self { wic })
    }

    /// The first icon of `exe_path`, `px` pixels square, as a PBGRA bitmap.
    pub fn load(&self, exe_path: &str, px: u32) -> Option<IWICBitmapSource> {
        let path = HSTRING::from(exe_path);
        let mut icon = HICON::default();
        // SAFETY: valid path and out-pointer; the icon is destroyed below once
        // WIC has copied its pixels.
        unsafe {
            SHDefExtractIconW(&path, 0, 0, Some(&mut icon), None, px.clamp(16, 256))
                .ok()
                .ok()?;
            if icon.is_invalid() {
                return None;
            }
            let bitmap = self.wic.CreateBitmapFromHICON(icon);
            let _ = DestroyIcon(icon);
            let bitmap = bitmap.ok()?;
            let converter = self.wic.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &bitmap,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .ok()?;
            converter.cast().ok()
        }
    }
}
