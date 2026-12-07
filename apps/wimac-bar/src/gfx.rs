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
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_core::{Interface, Result, w};

/// Bar font size in DIPs.
pub const FONT_SIZE: f32 = 12.5;

/// Graphics objects shared by every bar window. Device-loss recovery: TODO(M2).
pub struct Gfx {
    /// Composition device (created from the D2D device so surfaces hand out
    /// `ID2D1DeviceContext`s).
    pub dcomp: IDCompositionDesktopDevice,
    /// Semibold format for the WiMac label.
    pub label: IDWriteTextFormat,
    /// Regular format for date and time.
    pub regular: IDWriteTextFormat,
    /// Segoe Fluent Icons for status glyphs.
    pub icons: IDWriteTextFormat,
    /// Large regular text (launcher search box).
    pub large: IDWriteTextFormat,
    dwrite: IDWriteFactory,
    _d2d: ID2D1Device,
}

impl Gfx {
    /// Create hardware D3D11 → D2D → DComp devices and text formats.
    pub fn new() -> Result<Self> {
        let mut d3d: Option<ID3D11Device> = None;
        // Hardware first; Windows' software rasteriser (WARP) on machines
        // without a usable GPU (VMs, remote sessions, CI).
        for driver in [
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP,
        ] {
            // SAFETY: out-pointer is a valid Option<ID3D11Device>; other args are constants.
            let created = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d),
                    None,
                    None,
                )
            };
            if created.is_ok() && d3d.is_some() {
                break;
            }
            if driver != D3D_DRIVER_TYPE_HARDWARE {
                created?;
            }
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
        let make_font = |family: windows_core::PCWSTR,
                         weight: DWRITE_FONT_WEIGHT,
                         size: f32|
         -> Result<IDWriteTextFormat> {
            // SAFETY: valid factory and static wide strings.
            unsafe {
                dwrite.CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!(""),
                )
            }
        };
        let make = |weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
            // SAFETY: valid factory and static wide strings.
            unsafe {
                dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    FONT_SIZE,
                    w!(""),
                )
            }
        };
        Ok(Self {
            label: make(DWRITE_FONT_WEIGHT_SEMI_BOLD)?,
            regular: make(DWRITE_FONT_WEIGHT_NORMAL)?,
            icons: make_font(w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL, 14.0)?,
            large: make_font(
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_NORMAL,
                18.0,
            )?,
            dcomp,
            dwrite,
            _d2d: d2d,
        })
    }

    /// Lay out a single line of text; returns the layout and its width and height in DIPs.
    pub fn layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
    ) -> Result<(IDWriteTextLayout, f32, f32)> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: valid factory/format; `wide` outlives the call; metrics out-pointer valid.
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, format, 4096.0, 256.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok((layout, m.widthIncludingTrailingWhitespace, m.height))
        }
    }

    /// Commit all pending composition changes atomically.
    pub fn commit(&self) -> Result<()> {
        // SAFETY: valid device.
        unsafe { self.dcomp.Commit() }
    }
}
