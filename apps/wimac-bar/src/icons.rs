//! Application icons for the mixer: extracted from the executable with the
//! documented `SHDefExtractIconW` and converted with WIC into a premultiplied
//! BGRA bitmap Direct2D can draw.

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ, HPALETTE};
use windows::Win32::Graphics::Imaging::WICBitmapUsePremultipliedAlpha;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF_ICONONLY,
};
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

    /// The shell's icon for a file (the image Explorer shows), `px` square,
    /// as a PBGRA bitmap. Gives crisp large icons, including for shortcuts.
    pub fn load_shell(&self, path: &str, px: u32) -> Option<IWICBitmapSource> {
        let wide = HSTRING::from(path);
        let side = px.clamp(16, 256) as i32;
        // SAFETY: valid path string; the HBITMAP is deleted below once WIC has
        // copied its pixels.
        unsafe {
            let factory: IShellItemImageFactory =
                SHCreateItemFromParsingName(&wide, None::<&IBindCtx>).ok()?;
            let hbitmap = factory
                .GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY)
                .ok()?;
            let bitmap = self.wic.CreateBitmapFromHBITMAP(
                hbitmap,
                HPALETTE::default(),
                WICBitmapUsePremultipliedAlpha,
            );
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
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
