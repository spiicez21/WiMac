//! A custom Direct2D effect with an HLSL pixel shader: the "liquid glass"
//! rim light on the notch.
//!
//! Input: a shape's coverage (anything drawn in white with alpha). Output: a
//! soft highlight that follows the shape's edge, lit from above, plus an
//! optional bright sheen band sweeping across. Drawn over the shape with
//! normal blending.
//!
//! The shader is compiled once at run time by Windows' own HLSL compiler
//! (d3dcompiler_47.dll ships with Windows), so building WiMac needs no
//! shader toolchain. Parameters come from [`set_params`] before each draw;
//! the effect reads them when it renders. If anything fails (an old driver,
//! no compiler), [`create`] returns `None` and the notch is drawn plainly.

use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::{
    D2D1_CHANGE_TYPE, D2D1_PIXEL_OPTIONS_NONE, ID2D1DeviceContext, ID2D1DrawInfo,
    ID2D1DrawTransform, ID2D1DrawTransform_Impl, ID2D1Effect, ID2D1EffectContext, ID2D1EffectImpl,
    ID2D1EffectImpl_Impl, ID2D1Factory1, ID2D1Transform_Impl, ID2D1TransformGraph,
    ID2D1TransformNode_Impl,
};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows_core::{GUID, IUnknown, IUnknownImpl, Interface, PCSTR, Ref, Result, implement, s};

/// Class id of the effect (WiMac's own).
pub const CLSID_RIM: GUID = GUID::from_u128(0x5a1c_7e2b_9f3d_4c61_8a0e_2b7d_4e19_c6a3);
/// Id of its pixel shader.
const SHADER_ID: GUID = GUID::from_u128(0x5a1c_7e2b_9f3d_4c61_8a0e_2b7d_4e19_c6a4);

/// The pixel shader. `TEXCOORD0.xy` is the input sample position and `.zw`
/// one texel's size (Direct2D's convention for effect inputs).
pub const HLSL: &str = r#"
Texture2D InputTexture : register(t0);
SamplerState InputSampler : register(s0);
cbuffer Params : register(b0) {
    float rim;      // rim strength 0..1
    float sheen;    // sheen strength 0..1
    float phase;    // sheen centre, in scene px
    float width;    // sheen half-width, px
};
float alphaAt(float2 uv) { return InputTexture.Sample(InputSampler, uv).a; }
float4 main(float4 pos : SV_POSITION, float4 scene : SCENE_POSITION,
            float4 tex : TEXCOORD0) : SV_Target {
    float2 uv = tex.xy;
    float2 px = tex.zw * 1.5;
    float a = alphaAt(uv);
    // Coverage gradient: zero inside and outside, large at the edge.
    float gx = alphaAt(uv + float2(px.x, 0)) - alphaAt(uv - float2(px.x, 0));
    float gy = alphaAt(uv + float2(0, px.y)) - alphaAt(uv - float2(0, px.y));
    float edge = saturate(length(float2(gx, gy)) * 1.2);
    // Light from above-left: brightest where the edge faces up/left.
    float2 n = normalize(-float2(gx, gy) + 1e-5);
    float lit = 0.35 + 0.65 * saturate(dot(n, normalize(float2(-0.35, -1.0))));
    // A soft band sweeping horizontally, only inside the shape.
    float d = (scene.x - phase) / max(width, 1.0);
    float band = exp(-d * d) * a;
    float k = saturate(edge * lit * rim * 0.55 + band * sheen * 0.22);
    return float4(k, k, k, k);
}
"#;

/// Pure: the sheen's centre for animation progress `t` (0..=1) across a
/// shape spanning `left..right` px: from just before to just after it.
pub fn sheen_phase(t: f32, left: f32, right: f32, half_width: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    (left - half_width) + (right - left + 2.0 * half_width) * t
}

thread_local! {
    /// Parameters for the next render (UI thread only).
    static PARAMS: Cell<[f32; 4]> = const { Cell::new([1.0, 0.0, 0.0, 60.0]) };
    /// Compiled shader bytecode, once per thread.
    static BYTECODE: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
    /// Whether the effect class is registered with this thread's factory.
    static REGISTERED: Cell<bool> = const { Cell::new(false) };
}

/// Set the rim strength, sheen strength, sheen centre (scene px) and sheen
/// half-width for the next draw.
pub fn set_params(rim: f32, sheen: f32, phase: f32, half_width: f32) {
    PARAMS.with(|p| p.set([rim, sheen, phase, half_width]));
}

fn compile() -> Option<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source slice outlives the call; out-pointers are valid.
    let ok = unsafe {
        D3DCompile(
            HLSL.as_ptr().cast(),
            HLSL.len(),
            s!("wimac-rim"),
            None,
            None::<&windows::Win32::Graphics::Direct3D::ID3DInclude>,
            s!("main"),
            s!("ps_4_0_level_9_1"),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if ok.is_err() {
        if let Some(e) = errors {
            // SAFETY: the blob holds the compiler's NUL-terminated message.
            let msg = unsafe { PCSTR(e.GetBufferPointer().cast()).to_string() };
            eprintln!(
                "wimac-bar: rim shader didn't compile: {}",
                msg.unwrap_or_default()
            );
        }
        return None;
    }
    let code = code?;
    // SAFETY: pointer and size describe the blob's own buffer.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Some(bytes.to_vec())
}

fn bytecode() -> Option<Vec<u8>> {
    BYTECODE.with(|b| {
        if b.borrow().is_none() {
            *b.borrow_mut() = compile();
        }
        b.borrow().clone()
    })
}

/// The effect object Direct2D drives.
#[implement(ID2D1EffectImpl, ID2D1DrawTransform)]
struct Rim {
    draw_info: RefCell<Option<ID2D1DrawInfo>>,
}

impl ID2D1EffectImpl_Impl for Rim_Impl {
    fn Initialize(
        &self,
        context: Ref<'_, ID2D1EffectContext>,
        graph: Ref<'_, ID2D1TransformGraph>,
    ) -> Result<()> {
        let code = bytecode().ok_or_else(windows_core::Error::empty)?;
        let context = context.ok()?;
        // SAFETY: valid context; the bytecode outlives the call.
        unsafe { context.LoadPixelShader(&SHADER_ID, &code)? };
        let node: ID2D1DrawTransform = self.to_object().to_interface();
        // SAFETY: valid graph; one transform node for one input.
        unsafe { graph.ok()?.SetSingleTransformNode(&node) }
    }

    fn PrepareForRender(&self, _change: D2D1_CHANGE_TYPE) -> Result<()> {
        let params = PARAMS.with(Cell::get);
        if let Some(info) = self.draw_info.borrow().as_ref() {
            let bytes: Vec<u8> = params.iter().flat_map(|v| v.to_le_bytes()).collect();
            // SAFETY: 16 bytes matching the shader's constant buffer.
            unsafe { info.SetPixelShaderConstantBuffer(&bytes)? };
        }
        Ok(())
    }

    fn SetGraph(&self, _graph: Ref<'_, ID2D1TransformGraph>) -> Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }
}

impl ID2D1TransformNode_Impl for Rim_Impl {
    fn GetInputCount(&self) -> u32 {
        1
    }
}

impl ID2D1Transform_Impl for Rim_Impl {
    fn MapOutputRectToInputRects(
        &self,
        output: *const RECT,
        inputs: *mut RECT,
        count: u32,
    ) -> Result<()> {
        if count != 1 || output.is_null() || inputs.is_null() {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        // SAFETY: Direct2D passes one valid output rect and room for one input.
        unsafe {
            let o = *output;
            // Two extra pixels for the edge samples.
            *inputs = RECT {
                left: o.left - 2,
                top: o.top - 2,
                right: o.right + 2,
                bottom: o.bottom + 2,
            };
        }
        Ok(())
    }

    fn MapInputRectsToOutputRect(
        &self,
        inputs: *const RECT,
        _opaque: *const RECT,
        count: u32,
        output: *mut RECT,
        output_opaque: *mut RECT,
    ) -> Result<()> {
        if count != 1 || inputs.is_null() || output.is_null() || output_opaque.is_null() {
            return Err(windows::Win32::Foundation::E_INVALIDARG.into());
        }
        // SAFETY: Direct2D passes one input rect and two writable outputs.
        unsafe {
            *output = *inputs;
            *output_opaque = RECT::default();
        }
        Ok(())
    }

    fn MapInvalidRect(&self, _index: u32, invalid: &RECT) -> Result<RECT> {
        Ok(*invalid)
    }
}

impl ID2D1DrawTransform_Impl for Rim_Impl {
    fn SetDrawInfo(&self, info: Ref<'_, ID2D1DrawInfo>) -> Result<()> {
        let info = info.ok()?.clone();
        // SAFETY: valid draw info; the shader was loaded in Initialize.
        unsafe { info.SetPixelShader(&SHADER_ID, D2D1_PIXEL_OPTIONS_NONE)? };
        *self.draw_info.borrow_mut() = Some(info);
        Ok(())
    }
}

unsafe extern "system" fn factory(out: *mut Option<IUnknown>) -> windows_core::HRESULT {
    let rim: IUnknown = Rim {
        draw_info: RefCell::new(None),
    }
    .into();
    // SAFETY: Direct2D passes a valid out-pointer.
    unsafe { *out = Some(rim) };
    windows_core::HRESULT(0)
}

const XML: &str = "<?xml version='1.0'?>\
<Effect>\
<Property name='DisplayName' type='string' value='WiMac rim light'/>\
<Property name='Author' type='string' value='WiMac'/>\
<Property name='Category' type='string' value='Stylize'/>\
<Property name='Description' type='string' value='Edge light and sheen for glass shapes'/>\
<Inputs><Input name='Source'/></Inputs>\
</Effect>";

/// A rim-light effect for `dc`, registering the class on first use.
/// `None` when custom shaders aren't available here.
pub fn create(dc: &ID2D1DeviceContext) -> Option<ID2D1Effect> {
    if !REGISTERED.with(Cell::get) {
        bytecode()?;
        // SAFETY: plain interface queries and a registration with static data.
        let registered = unsafe {
            let f: ID2D1Factory1 = dc.GetFactory().ok()?.cast().ok()?;
            f.RegisterEffectFromString(
                &CLSID_RIM,
                &windows_core::HSTRING::from(XML),
                None,
                Some(std::mem::transmute(
                    factory as unsafe extern "system" fn(_) -> _,
                )),
            )
        };
        if let Err(e) = registered {
            eprintln!("wimac-bar: rim effect unavailable: {e}");
            return None;
        }
        REGISTERED.with(|r| r.set(true));
    }
    // SAFETY: the class is registered with this device's factory.
    unsafe { dc.CreateEffect(&CLSID_RIM) }.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheen_sweeps_from_before_to_after_the_shape() {
        assert_eq!(sheen_phase(0.0, 100.0, 300.0, 40.0), 60.0);
        assert_eq!(sheen_phase(1.0, 100.0, 300.0, 40.0), 340.0);
        assert_eq!(sheen_phase(2.0, 100.0, 300.0, 40.0), 340.0, "clamped");
    }

    #[test]
    fn shader_compiles_with_the_windows_compiler() {
        let code = compile().expect("HLSL compiles");
        assert!(code.len() > 100);
    }
}
