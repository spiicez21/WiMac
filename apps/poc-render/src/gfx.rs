//! Shared Direct3D / Direct2D / DirectComposition / DirectWrite objects.

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_core::{Interface, Result, w};

/// Graphics objects shared by every bar window.
///
/// Device-loss recovery is out of scope for the PoC.
pub struct Gfx {
    /// Composition device (created from the D2D device so surfaces hand out
    /// `ID2D1DeviceContext`s).
    pub dcomp: IDCompositionDesktopDevice,
    /// Left-aligned label text format.
    pub text_left: IDWriteTextFormat,
    /// Right-aligned clock text format.
    pub text_right: IDWriteTextFormat,
    _d2d: ID2D1Device,
}

impl Gfx {
    /// Create hardware D3D11 → D2D → DComp devices and text formats.
    pub fn new() -> Result<Self> {
        let mut d3d: Option<ID3D11Device> = None;
        // SAFETY: out-pointer is a valid Option<ID3D11Device>; other args are constants.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
        }
        let d3d =
            d3d.ok_or_else(|| windows_core::Error::from_hresult(windows_core::HRESULT(-1)))?;
        let dxgi: IDXGIDevice = d3d.cast()?;
        // SAFETY: factory creation with constant arguments; COM refcounts handled by windows-rs.
        let (d2d, dcomp, dwrite) = unsafe {
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = factory.CreateDevice(&dxgi)?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&d2d)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            (d2d, dcomp, dwrite)
        };
        let make = |trailing: bool| -> Result<IDWriteTextFormat> {
            // SAFETY: valid factory and static wide strings.
            unsafe {
                let f = dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    13.0,
                    w!("en-us"),
                )?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                if trailing {
                    f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING)?;
                }
                Ok(f)
            }
        };
        Ok(Self {
            text_left: make(false)?,
            text_right: make(true)?,
            dcomp,
            _d2d: d2d,
        })
    }

    /// Commit all pending composition changes atomically.
    pub fn commit(&self) -> Result<()> {
        // SAFETY: valid device.
        unsafe { self.dcomp.Commit() }
    }
}
