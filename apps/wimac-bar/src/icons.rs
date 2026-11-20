//! Application icons for the mixer: extracted from the executable with the
//! documented `SHDefExtractIconW` and converted with WIC into a premultiplied
//! BGRA bitmap Direct2D can draw.

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ, HPALETTE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
};
use windows::Win32::Graphics::Imaging::{
    WICBitmapCacheOnLoad, WICBitmapUsePremultipliedAlpha, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHDefExtractIconW, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows_core::{HSTRING, Interface};

/// Pure: the size to ask Windows for when an icon will be shown at `px`.
///
/// Windows only stores icons at a few sizes (16, 24, 32, 48, 256…); asking for
/// the on-screen size (e.g. 50 px at 125%) makes it upscale a smaller image,
/// which looks pixelated. Ask for at least twice the size, rounded up to 256
/// (the high-quality image), and let Direct2D scale it down smoothly.
pub fn source_size(px: u32) -> u32 {
    if px.saturating_mul(2) <= 48 { 48 } else { 256 }
}

/// Icon loader holding one WIC factory. Create on the UI thread after COM init.
pub struct Icons {
    wic: IWICImagingFactory,
    /// Shell icons by (lower-cased path, pixel size). The dock is rebuilt
    /// whenever apps open or close; without this every rebuild reloaded every
    /// icon (~30 ms each) on the UI thread. Failures are cached too.
    shell_cache:
        std::cell::RefCell<std::collections::HashMap<(String, u32), Option<IWICBitmapSource>>>,
}

impl Icons {
    /// Create the WIC factory.
    pub fn new() -> windows_core::Result<Self> {
        // SAFETY: COM is initialised on this thread by the caller.
        let wic =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self {
            wic,
            shell_cache: Default::default(),
        })
    }

    /// The first icon of `exe_path`, `px` pixels square, as a PBGRA bitmap.
    pub fn load(&self, exe_path: &str, px: u32) -> Option<IWICBitmapSource> {
        let path = HSTRING::from(exe_path);
        let mut icon = HICON::default();
        // SAFETY: valid path and out-pointer; the icon is destroyed below once
        // WIC has copied its pixels.
        unsafe {
            SHDefExtractIconW(&path, 0, 0, Some(&mut icon), None, source_size(px))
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

    /// Decode encoded image bytes (PNG/JPEG, e.g. album art) into a PBGRA
    /// bitmap. Pixels are copied into a WIC bitmap, so `bytes` need not outlive
    /// the result.
    pub fn decode(&self, bytes: &[u8]) -> Option<IWICBitmapSource> {
        // SAFETY: the WIC stream reads `bytes` only during this call; the
        // final CreateBitmapFromSource copies the converted pixels.
        unsafe {
            let stream = self.wic.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = self
                .wic
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let frame = decoder.GetFrame(0).ok()?;
            let converter = self.wic.CreateFormatConverter().ok()?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .ok()?;
            let copy = self
                .wic
                .CreateBitmapFromSource(&converter, WICBitmapCacheOnLoad)
                .ok()?;
            copy.cast().ok()
        }
    }

    /// The shell's icon for a file (the image Explorer shows), `px` square,
    /// as a PBGRA bitmap. Gives crisp large icons, including for shortcuts.
    pub fn load_shell(&self, path: &str, px: u32) -> Option<IWICBitmapSource> {
        let key = (path.to_lowercase(), px);
        if let Some(hit) = self.shell_cache.borrow().get(&key) {
            return hit.clone();
        }
        let loaded = self.load_shell_uncached(path, px);
        self.shell_cache.borrow_mut().insert(key, loaded.clone());
        loaded
    }

    fn load_shell_uncached(&self, path: &str, px: u32) -> Option<IWICBitmapSource> {
        let wide = HSTRING::from(path);
        let side = source_size(px) as i32;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_larger_source_images() {
        assert_eq!(source_size(16), 48, "small glyph-size icons");
        assert_eq!(source_size(20), 48);
        assert_eq!(source_size(25), 256, "mixer icons at 125%");
        assert_eq!(source_size(50), 256, "dock icons at 125%");
        assert_eq!(source_size(400), 256, "capped");
    }
}
