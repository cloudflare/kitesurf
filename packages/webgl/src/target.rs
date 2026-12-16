// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Render targets, FBO attachments, depth/stencil, blending, blit, and readPixels.

use crate::math::Lane4;
use crate::shader::ir::MAX_MRT_OUTPUTS;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_add, f32x4_mul, f32x4_splat, i16x8_add, i16x8_mul, i16x8_narrow_i32x4, i16x8_shl,
    i16x8_shuffle, i16x8_splat, i16x8_sub, i32x4, i32x4_extract_lane, i32x4_splat,
    i32x4_trunc_sat_f32x4, i8x16_shuffle, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16,
    u16x8_shr, u64x2, u64x2_extract_lane, u8x16_narrow_i16x8, v128, v128_or,
};

/// Largest supported render-target width or height.
pub const MAX_TARGET_DIM: u32 = 4096;

/// Largest buffer `read_pixels_typed` will allocate: the 32 MiB isolate memory cap.
pub const MAX_READ_PIXELS_BYTES: usize = 32 * 1024 * 1024;

/// `GL_INVALID_ENUM`, returned by `read_pixels_typed` for an unknown enum.
pub const INVALID_ENUM: u32 = 0x0500;
/// `GL_INVALID_VALUE`, returned by `read_pixels_typed` for impossible bounds.
pub const INVALID_VALUE: u32 = 0x0501;
/// `GL_INVALID_OPERATION`, returned by `read_pixels_typed` for a mismatched format/type.
pub const INVALID_OPERATION: u32 = 0x0502;
/// `GL_OUT_OF_MEMORY`, returned when a readback would exceed the byte budget.
pub const OUT_OF_MEMORY: u32 = 0x0505;

/// Client pixel formats `read_pixels_typed` accepts.
const GL_RED: u32 = 0x1903;
const GL_RG: u32 = 0x8227;
const GL_RGB: u32 = 0x1907;
const GL_RGBA: u32 = 0x1908;
const GL_RED_INTEGER: u32 = 0x8D94;
const GL_RG_INTEGER: u32 = 0x8228;
const GL_RGB_INTEGER: u32 = 0x8D98;
const GL_RGBA_INTEGER: u32 = 0x8D99;

/// Client pixel types `read_pixels_typed` accepts.
const GL_UNSIGNED_BYTE: u32 = 0x1401;
const GL_FLOAT: u32 = 0x1406;
const GL_HALF_FLOAT: u32 = 0x140B;
const GL_HALF_FLOAT_OES: u32 = 0x8D61;
const GL_UNSIGNED_INT: u32 = 0x1405;
const GL_INT: u32 = 0x1404;

// Row 0 of every plane is the TOP of the image (canvas/PNG top-down layout).
// WebGL is Y-up: convert a GL row `gl_y` to a top-down row with
// `y_top = height - 1 - gl_y`. Scissor, viewport, readPixels and blit rects
// arrive in GL coordinates and are converted at this boundary.

/// Integer pixel rectangle in top-down space unless documented as WebGL bottom-left space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    /// Overlapping region; empty when the rectangles do not touch.
    pub fn intersect(self, other: Self) -> Self {
        let x0 = i64::from(self.x).max(i64::from(other.x));
        let y0 = i64::from(self.y).max(i64::from(other.y));
        let x1 =
            (i64::from(self.x) + i64::from(self.w)).min(i64::from(other.x) + i64::from(other.w));
        let y1 =
            (i64::from(self.y) + i64::from(self.h)).min(i64::from(other.y) + i64::from(other.h));
        let max = i64::from(i32::MAX);
        Self {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0).clamp(0, max) as i32,
            h: (y1 - y0).clamp(0, max) as i32,
        }
    }

    pub fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// Source or destination blend factor (`glBlendFunc`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendFactor {
    Zero,
    One,
    SrcColor,
    OneMinusSrcColor,
    DstColor,
    OneMinusDstColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    ConstantColor,
    OneMinusConstantColor,
    ConstantAlpha,
    OneMinusConstantAlpha,
    SrcAlphaSaturate,
}

impl BlendFactor {
    pub fn from_gl(value: u32) -> Option<Self> {
        Some(match value {
            0x0000 => Self::Zero,
            0x0001 => Self::One,
            0x0300 => Self::SrcColor,
            0x0301 => Self::OneMinusSrcColor,
            0x0306 => Self::DstColor,
            0x0307 => Self::OneMinusDstColor,
            0x0302 => Self::SrcAlpha,
            0x0303 => Self::OneMinusSrcAlpha,
            0x0304 => Self::DstAlpha,
            0x0305 => Self::OneMinusDstAlpha,
            0x8001 => Self::ConstantColor,
            0x8002 => Self::OneMinusConstantColor,
            0x8003 => Self::ConstantAlpha,
            0x8004 => Self::OneMinusConstantAlpha,
            0x0308 => Self::SrcAlphaSaturate,
            _ => return None,
        })
    }
}

/// Blend equation (`glBlendEquation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendEquation {
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

impl BlendEquation {
    pub fn from_gl(value: u32) -> Option<Self> {
        Some(match value {
            0x8006 => Self::Add,
            0x800A => Self::Subtract,
            0x800B => Self::ReverseSubtract,
            0x8007 => Self::Min,
            0x8008 => Self::Max,
            _ => return None,
        })
    }
}

/// Blend state for one draw buffer (WebGL 1 and 2 share this shape).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlendState {
    pub enabled: bool,
    pub src_rgb: BlendFactor,
    pub dst_rgb: BlendFactor,
    pub src_alpha: BlendFactor,
    pub dst_alpha: BlendFactor,
    pub eq_rgb: BlendEquation,
    pub eq_alpha: BlendEquation,
    pub constant_color: [f32; 4],
}

impl Default for BlendState {
    fn default() -> Self {
        Self {
            enabled: false,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::Zero,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::Add,
            constant_color: [0.0; 4],
        }
    }
}

#[inline(always)]
fn invert_rgba(c: [f32; 4]) -> [f32; 4] {
    core::array::from_fn(|i| 1.0 - c[i])
}

#[inline(always)]
fn blend_factor(factor: BlendFactor, src: [f32; 4], dst: [f32; 4], constant: [f32; 4]) -> [f32; 4] {
    match factor {
        BlendFactor::Zero => [0.0; 4],
        BlendFactor::One => [1.0; 4],
        BlendFactor::SrcColor => src,
        BlendFactor::OneMinusSrcColor => invert_rgba(src),
        BlendFactor::DstColor => dst,
        BlendFactor::OneMinusDstColor => invert_rgba(dst),
        BlendFactor::SrcAlpha => [src[3]; 4],
        BlendFactor::OneMinusSrcAlpha => [1.0 - src[3]; 4],
        BlendFactor::DstAlpha => [dst[3]; 4],
        BlendFactor::OneMinusDstAlpha => [1.0 - dst[3]; 4],
        BlendFactor::ConstantColor => constant,
        BlendFactor::OneMinusConstantColor => invert_rgba(constant),
        BlendFactor::ConstantAlpha => [constant[3]; 4],
        BlendFactor::OneMinusConstantAlpha => [1.0 - constant[3]; 4],
        BlendFactor::SrcAlphaSaturate => {
            let f = src[3].min(1.0 - dst[3]);
            [f, f, f, 1.0]
        }
    }
}

#[inline(always)]
fn blend_equation(eq: BlendEquation, src: f32, dst: f32) -> f32 {
    match eq {
        BlendEquation::Add => src + dst,
        BlendEquation::Subtract => src - dst,
        BlendEquation::ReverseSubtract => dst - src,
        BlendEquation::Min => src.min(dst),
        BlendEquation::Max => src.max(dst),
    }
}

/// Applies separate RGB/alpha blending; a disabled state returns `src` unchanged.
#[inline(always)]
pub fn blend_rgba(src: [f32; 4], dst: [f32; 4], state: &BlendState) -> [f32; 4] {
    if !state.enabled {
        return src;
    }
    // MIN/MAX ignore blend factors, so they collapse to one component-wise op.
    if state.eq_rgb == BlendEquation::Min && state.eq_alpha == BlendEquation::Min {
        return core::array::from_fn(|i| src[i].min(dst[i]));
    }
    if state.eq_rgb == BlendEquation::Max && state.eq_alpha == BlendEquation::Max {
        return core::array::from_fn(|i| src[i].max(dst[i]));
    }
    if state.eq_rgb == BlendEquation::Add
        && state.eq_alpha == BlendEquation::ReverseSubtract
        && state.src_rgb == BlendFactor::SrcAlpha
        && state.dst_rgb == BlendFactor::OneMinusSrcAlpha
        && state.src_alpha == BlendFactor::One
        && state.dst_alpha == BlendFactor::OneMinusSrcAlpha
    {
        let sa = src[3];
        let inv = 1.0 - sa;
        return [
            src[0] * sa + dst[0] * inv,
            src[1] * sa + dst[1] * inv,
            src[2] * sa + dst[2] * inv,
            dst[3] * inv - src[3] * 1.0,
        ];
    }
    if state.eq_rgb != BlendEquation::Add || state.eq_alpha != BlendEquation::Add {
        return blend_rgba_general(src, dst, state);
    }
    // Common Add modes skip the four factor matches; formulas mirror the general path.
    let (sr, dr) = (state.src_rgb, state.dst_rgb);
    let (sa_f, da_f) = (state.src_alpha, state.dst_alpha);
    let sa = src[3];
    let inv = 1.0 - sa;
    if sr == BlendFactor::SrcAlpha
        && dr == BlendFactor::OneMinusSrcAlpha
        && sa_f == BlendFactor::SrcAlpha
        && da_f == BlendFactor::OneMinusSrcAlpha
    {
        return [
            src[0] * sa + dst[0] * inv,
            src[1] * sa + dst[1] * inv,
            src[2] * sa + dst[2] * inv,
            src[3] * sa + dst[3] * inv,
        ];
    }
    if sr == BlendFactor::SrcAlpha
        && dr == BlendFactor::OneMinusSrcAlpha
        && sa_f == BlendFactor::Zero
        && da_f == BlendFactor::One
    {
        // Alpha `ZERO`/`ONE` keeps the destination alpha, including its signed zero.
        return [
            src[0] * sa + dst[0] * inv,
            src[1] * sa + dst[1] * inv,
            src[2] * sa + dst[2] * inv,
            src[3] * 0.0 + dst[3] * 1.0,
        ];
    }
    if sr == BlendFactor::One
        && dr == BlendFactor::OneMinusSrcAlpha
        && sa_f == BlendFactor::One
        && da_f == BlendFactor::OneMinusSrcAlpha
    {
        return [
            src[0] + dst[0] * inv,
            src[1] + dst[1] * inv,
            src[2] + dst[2] * inv,
            src[3] + dst[3] * inv,
        ];
    }
    if sr == BlendFactor::One
        && dr == BlendFactor::One
        && sa_f == BlendFactor::One
        && da_f == BlendFactor::One
    {
        return [
            src[0] + dst[0],
            src[1] + dst[1],
            src[2] + dst[2],
            src[3] + dst[3],
        ];
    }
    if sr == BlendFactor::SrcAlpha
        && dr == BlendFactor::One
        && sa_f == BlendFactor::SrcAlpha
        && da_f == BlendFactor::One
    {
        return [
            src[0] * sa + dst[0],
            src[1] * sa + dst[1],
            src[2] * sa + dst[2],
            src[3] * sa + dst[3],
        ];
    }
    if sr == BlendFactor::DstColor
        && dr == BlendFactor::Zero
        && sa_f == BlendFactor::DstColor
        && da_f == BlendFactor::Zero
    {
        // The `dst * 0.0` term keeps negative-zero and NaN results bit-identical.
        return [
            src[0] * dst[0] + dst[0] * 0.0,
            src[1] * dst[1] + dst[1] * 0.0,
            src[2] * dst[2] + dst[2] * 0.0,
            src[3] * dst[3] + dst[3] * 0.0,
        ];
    }
    blend_rgba_general(src, dst, state)
}

/// General blend path; out of line so the Add fast paths stay small and inlinable.
#[cold]
#[inline(never)]
fn blend_rgba_general(src: [f32; 4], dst: [f32; 4], state: &BlendState) -> [f32; 4] {
    let sf = blend_factor(state.src_rgb, src, dst, state.constant_color);
    let df = blend_factor(state.dst_rgb, src, dst, state.constant_color);
    let saf = blend_factor(state.src_alpha, src, dst, state.constant_color);
    let daf = blend_factor(state.dst_alpha, src, dst, state.constant_color);
    // MIN/MAX ignore blend factors per the GL spec; other equations apply them.
    let rgb_minmax = matches!(state.eq_rgb, BlendEquation::Min | BlendEquation::Max);
    let rgb: [f32; 3] = core::array::from_fn(|i| {
        let (s, d) = if rgb_minmax {
            (src[i], dst[i])
        } else {
            (src[i] * sf[i], dst[i] * df[i])
        };
        blend_equation(state.eq_rgb, s, d)
    });
    let alpha_minmax = matches!(state.eq_alpha, BlendEquation::Min | BlendEquation::Max);
    let (s, d) = if alpha_minmax {
        (src[3], dst[3])
    } else {
        (src[3] * saf[3], dst[3] * daf[3])
    };
    [rgb[0], rgb[1], rgb[2], blend_equation(state.eq_alpha, s, d)]
}

/// Depth/stencil comparison function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareFunc {
    Never,
    Less,
    Equal,
    Lequal,
    Greater,
    Notequal,
    Gequal,
    Always,
}

impl CompareFunc {
    pub fn from_gl(value: u32) -> Option<Self> {
        Some(match value {
            0x0200 => Self::Never,
            0x0201 => Self::Less,
            0x0202 => Self::Equal,
            0x0203 => Self::Lequal,
            0x0204 => Self::Greater,
            0x0205 => Self::Notequal,
            0x0206 => Self::Gequal,
            0x0207 => Self::Always,
            _ => return None,
        })
    }

    #[inline(always)]
    pub fn test_f32(self, a: f32, b: f32) -> bool {
        match self {
            Self::Never => false,
            Self::Less => a < b,
            Self::Equal => a == b,
            Self::Lequal => a <= b,
            Self::Greater => a > b,
            Self::Notequal => a != b,
            Self::Gequal => a >= b,
            Self::Always => true,
        }
    }

    #[inline(always)]
    pub fn test_u8(self, a: u8, b: u8) -> bool {
        match self {
            Self::Never => false,
            Self::Less => a < b,
            Self::Equal => a == b,
            Self::Lequal => a <= b,
            Self::Greater => a > b,
            Self::Notequal => a != b,
            Self::Gequal => a >= b,
            Self::Always => true,
        }
    }
}

/// Stencil operation (`glStencilOp`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StencilOp {
    Keep,
    Zero,
    Replace,
    Incr,
    IncrWrap,
    Decr,
    DecrWrap,
    Invert,
}

impl StencilOp {
    pub fn from_gl(value: u32) -> Option<Self> {
        Some(match value {
            0x1E00 => Self::Keep,
            0x0000 => Self::Zero,
            0x1E01 => Self::Replace,
            0x1E02 => Self::Incr,
            0x8507 => Self::IncrWrap,
            0x1E03 => Self::Decr,
            0x8508 => Self::DecrWrap,
            0x150A => Self::Invert,
            _ => return None,
        })
    }

    #[inline(always)]
    pub fn apply(self, cur: u8, ref_val: u8) -> u8 {
        match self {
            Self::Keep => cur,
            Self::Zero => 0,
            Self::Replace => ref_val,
            Self::Incr => cur.saturating_add(1),
            Self::IncrWrap => cur.wrapping_add(1),
            Self::Decr => cur.saturating_sub(1),
            Self::DecrWrap => cur.wrapping_sub(1),
            Self::Invert => !cur,
        }
    }
}

/// Per-face stencil configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StencilFace {
    pub func: CompareFunc,
    pub ref_val: u8,
    pub read_mask: u8,
    pub write_mask: u8,
    pub fail: StencilOp,
    pub zfail: StencilOp,
    pub zpass: StencilOp,
}

impl Default for StencilFace {
    fn default() -> Self {
        Self {
            func: CompareFunc::Always,
            ref_val: 0,
            read_mask: 0xFF,
            write_mask: 0xFF,
            fail: StencilOp::Keep,
            zfail: StencilOp::Keep,
            zpass: StencilOp::Keep,
        }
    }
}

/// Front/back stencil state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StencilState {
    pub enabled: bool,
    pub front: StencilFace,
    pub back: StencilFace,
}

/// Stencil test: compare the masked reference against the masked buffer value.
#[inline(always)]
pub fn stencil_test(face: &StencilFace, buf_val: u8) -> bool {
    face.func
        .test_u8(face.ref_val & face.read_mask, buf_val & face.read_mask)
}

/// Masked stencil write: bits outside `write_mask` are preserved.
#[inline(always)]
pub fn stencil_write(cur: u8, new_val: u8, write_mask: u8) -> u8 {
    (cur & !write_mask) | (new_val & write_mask)
}

/// Depth test state (`glDepthFunc`, `glDepthMask`, `glDepthRange`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthState {
    pub test_enabled: bool,
    pub write_mask: bool,
    pub func: CompareFunc,
    pub range_near: f32,
    pub range_far: f32,
}

impl Default for DepthState {
    fn default() -> Self {
        Self {
            test_enabled: false,
            write_mask: true,
            func: CompareFunc::Less,
            range_near: 0.0,
            range_far: 1.0,
        }
    }
}

/// Converts a normalized `f32` channel to an 8-bit value with rounding.
#[inline(always)]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Exact linear -> sRGB transfer function (IEC 61966-2-1), unclamped.
#[inline(always)]
fn srgb_encode(c: f32) -> f32 {
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Rounds one linear channel to its sRGB-encoded byte, clamping the result.
#[inline(always)]
fn to_u8_srgb(v: f32) -> u8 {
    to_u8(srgb_encode(v))
}

/// Packs linear RGBA into sRGB bytes: RGB encoded, alpha linear.
#[cold]
#[inline(never)]
fn srgb_pack(rgba: [f32; 4]) -> [u8; 4] {
    [
        to_u8_srgb(rgba[0]),
        to_u8_srgb(rgba[1]),
        to_u8_srgb(rgba[2]),
        to_u8(rgba[3]),
    ]
}

/// 256-entry IEEE sRGB -> linear table, built once on first use.
static SRGB_TO_LINEAR: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();

/// Decodes one sRGB byte to linear light through the shared table.
#[inline(always)]
fn srgb_decode(b: u8) -> f32 {
    let table = SRGB_TO_LINEAR.get_or_init(|| {
        core::array::from_fn(|i| {
            let c = i as f32 / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    table[b as usize]
}

/// Number of `channels`-wide elements in a `w * h` plane, saturating on overflow.
fn plane_len(w: u32, h: u32, channels: usize) -> usize {
    (w as usize)
        .saturating_mul(h as usize)
        .saturating_mul(channels)
}

/// Rounds `value` up to the next multiple of `alignment` (at least 1).
fn align_up(value: usize, alignment: usize) -> usize {
    let alignment = alignment.max(1);
    value.saturating_add(alignment - 1) / alignment * alignment
}

/// RGBA8 bytes of one color plane, either linear or sRGB-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Bytes {
    /// Packed RGBA bytes, four per texel, in target row order.
    pub bytes: Vec<u8>,
    /// True when `bytes` hold sRGB-encoded RGB; alpha stays linear in both encodings.
    pub srgb: bool,
}

impl Rgba8Bytes {
    /// Allocates a zeroed plane with the requested encoding.
    pub fn new(width: u32, height: u32, srgb: bool) -> Self {
        Self {
            bytes: vec![0; plane_len(width, height, 4)],
            srgb,
        }
    }

    /// Packed RGBA bytes, in the order the target stores them.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reallocates to `width` x `height`, keeping the encoding and zeroing the contents.
    pub fn reset(&mut self, width: u32, height: u32) {
        self.bytes.clear();
        self.bytes.resize(plane_len(width, height, 4), 0);
    }
}

impl core::ops::Deref for Rgba8Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl core::ops::DerefMut for Rgba8Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

/// One color attachment plane: normalized 8-bit, sRGB-encoded 8-bit, or unclamped f32 RGBA.
#[derive(Clone, Debug)]
pub enum ColorPlane {
    Rgba8(Rgba8Bytes),
    Rgba32F(Vec<f32>),
}

impl ColorPlane {
    pub fn new_rgba8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, false))
    }

    pub fn new_srgb8_alpha8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, true))
    }

    pub fn new_rgba32f(w: u32, h: u32) -> Self {
        Self::Rgba32F(vec![0.0; plane_len(w, h, 4)])
    }

    pub fn byte_size(&self) -> usize {
        match self {
            Self::Rgba8(v) => v.len(),
            Self::Rgba32F(v) => v.len() * core::mem::size_of::<f32>(),
        }
    }

    /// Storage format of this plane.
    pub fn format(&self) -> ColorFormat {
        match self {
            Self::Rgba8(px) if px.srgb => ColorFormat::Srgb8Alpha8,
            Self::Rgba8(_) => ColorFormat::Rgba8,
            Self::Rgba32F(_) => ColorFormat::Rgba32F,
        }
    }

    #[inline(always)]
    pub fn read_rgba(&self, pixel_idx: usize) -> [f32; 4] {
        let base = pixel_idx * 4;
        match self {
            // An sRGB plane decodes RGB to linear light; alpha is always linear.
            Self::Rgba8(px) if px.srgb => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    srgb_decode(v[0]),
                    srgb_decode(v[1]),
                    srgb_decode(v[2]),
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba8(px) => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    v[0] as f32 / 255.0,
                    v[1] as f32 / 255.0,
                    v[2] as f32 / 255.0,
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba32F(v) => {
                let Some(v) = v.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[f32; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [v[0], v[1], v[2], v[3]]
            }
        }
    }

    #[inline(always)]
    pub fn write_rgba(&mut self, pixel_idx: usize, rgba: [f32; 4], color_mask: [bool; 4]) {
        let base = pixel_idx * 4;
        match self {
            // Linear RGB is encoded to sRGB before it reaches an sRGB plane.
            Self::Rgba8(px) if px.srgb => {
                if color_mask == [true; 4] {
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(srgb_pack(rgba)) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = if ch == 3 {
                                to_u8(rgba[3])
                            } else {
                                to_u8_srgb(rgba[ch])
                            };
                        }
                    }
                }
            }
            Self::Rgba8(px) => {
                if color_mask == [true; 4] {
                    let packed = rgba.map(to_u8);
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(packed) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = to_u8(rgba[ch]);
                        }
                    }
                }
            }
            Self::Rgba32F(v) => {
                if color_mask == [true; 4] {
                    let Some(dst) = v.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(rgba) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = v.get_mut(base + ch) {
                            *slot = rgba[ch];
                        }
                    }
                }
            }
        }
    }
}

/// Storage format of one color attachment plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Rgba8,
    /// sRGB-encoded RGB with linear alpha, stored as 4 bytes per texel.
    Srgb8Alpha8,
    Rgba32F,
}

impl ColorFormat {
    /// True for unclamped 32-bit float storage.
    pub fn is_float(self) -> bool {
        matches!(self, Self::Rgba32F)
    }

    /// Bytes per texel of one color plane.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 | Self::Srgb8Alpha8 => 4,
            Self::Rgba32F => 16,
        }
    }

    fn allocate(self, width: u32, height: u32) -> ColorPlane {
        match self {
            Self::Rgba8 => ColorPlane::new_rgba8(width, height),
            Self::Srgb8Alpha8 => ColorPlane::new_srgb8_alpha8(width, height),
            Self::Rgba32F => ColorPlane::new_rgba32f(width, height),
        }
    }
}

/// Edge length, in pixels, of one tile in the clean-plane bitset.
pub const TILE_CLEAN_SIZE: usize = 32;

/// Per-plane 32x32 grid bitsets: a set bit means every pixel of that tile equals the
/// stored clear value, so a tile load can fill from it without reading the plane.
/// Any plane mutation must clear the bits of the tiles it touches.
#[derive(Clone, Debug, Default)]
pub struct TileClean {
    tiles_x: usize,
    tiles_y: usize,
    color0: Vec<u64>,
    color0_val: [u8; 4],
    color0_f32_val: [u32; 4],
    color0_f32: bool,
    depth: Vec<u64>,
    depth_val: f32,
    stencil: Vec<u64>,
    stencil_val: u8,
    /// True while a whole-plane depth clear has not yet written the backing plane.
    depth_deferred: bool,
    /// True while a whole-plane stencil clear has not yet written the backing plane.
    stencil_deferred: bool,
}

impl TileClean {
    fn grid(width: u32, height: u32) -> (usize, usize) {
        let tiles_x = (width as usize).div_ceil(TILE_CLEAN_SIZE);
        let tiles_y = (height as usize).div_ceil(TILE_CLEAN_SIZE);
        (tiles_x, tiles_y)
    }

    fn words(tiles_x: usize, tiles_y: usize) -> usize {
        tiles_x.saturating_mul(tiles_y).div_ceil(64)
    }

    /// Rebuilds the bitset for a fresh target: each allocated plane holds its clear value.
    fn reset(&mut self, width: u32, height: u32, color0: bool, depth: bool, stencil: bool) {
        *self = Self::fresh(width, height, color0, depth, stencil);
    }

    /// The bitset for a fresh target: each allocated plane holds its clear value.
    fn fresh(width: u32, height: u32, color0: bool, depth: bool, stencil: bool) -> Self {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        Self {
            tiles_x,
            tiles_y,
            color0: Self::bits(words, color0),
            color0_val: [0; 4],
            color0_f32_val: [0; 4],
            color0_f32: false,
            depth: Self::bits(words, depth),
            depth_val: 1.0,
            stencil: Self::bits(words, stencil),
            stencil_val: 0,
            depth_deferred: false,
            stencil_deferred: false,
        }
    }

    fn bits(words: usize, clean: bool) -> Vec<u64> {
        if clean {
            vec![!0u64; words]
        } else {
            Vec::new()
        }
    }

    fn assign(bits: &mut Vec<u64>, words: usize, clean: bool) {
        bits.clear();
        if clean {
            bits.resize(words, !0u64);
        }
    }

    /// Marks every color tile clean at `val`, after a whole-plane clear.
    fn set_color0_all(&mut self, width: u32, height: u32, val: [u8; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_val = val;
        self.color0_f32 = false;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every color tile clean at the RGBA32F clear bits, after a whole-plane clear.
    fn set_color0_all_f32(&mut self, width: u32, height: u32, bits: [u32; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_f32_val = bits;
        self.color0_f32 = true;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// True when every color tile is still clean at `val`.
    fn color0_all_clean_u8(&self, width: u32, height: u32, val: [u8; 4]) -> bool {
        !self.color0_f32 && self.color0_val == val && self.color0_all_clean(width, height)
    }

    /// True when every color tile is still clean at the RGBA32F clear bits.
    fn color0_all_clean_f32(&self, width: u32, height: u32, bits: [u32; 4]) -> bool {
        self.color0_f32 && self.color0_f32_val == bits && self.color0_all_clean(width, height)
    }

    /// True when no tile of the color grid has been marked dirty.
    fn color0_all_clean(&self, width: u32, height: u32) -> bool {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        self.color0.len() == words && self.color0.iter().all(|word| *word == !0u64)
    }

    /// True when the bitset covers the grid and every tile is still clean.
    fn all_clean(bits: &[u64], tiles_x: usize, tiles_y: usize) -> bool {
        let words = Self::words(tiles_x, tiles_y);
        bits.len() == words && bits.iter().all(|word| *word == !0u64)
    }

    /// Marks every depth tile clean at `val` (clamped to 0..1), after a whole-plane clear.
    fn set_depth_all(&mut self, width: u32, height: u32, val: f32) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.depth_val = val.clamp(0.0, 1.0);
        Self::assign(&mut self.depth, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every stencil tile clean at `val`, after a whole-plane clear.
    fn set_stencil_all(&mut self, width: u32, height: u32, val: u8) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.stencil_val = val;
        Self::assign(&mut self.stencil, Self::words(tiles_x, tiles_y), true);
    }

    fn get(bits: &[u64], tiles_x: usize, tx: usize, ty: usize) -> bool {
        let index = ty.saturating_mul(tiles_x).saturating_add(tx);
        bits.get(index / 64)
            .is_some_and(|word| (word >> (index % 64)) & 1 != 0)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the color clear value.
    pub fn is_color0_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.color0, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the depth clear value.
    pub fn is_depth_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.depth, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the stencil clear value.
    pub fn is_stencil_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.stencil, self.tiles_x, tx, ty)
    }

    fn mark(bits: &mut [u64], tiles_x: usize, tiles_y: usize, rect: Rect) {
        if tiles_x == 0 || tiles_y == 0 || rect.is_empty() {
            return;
        }
        let tx0 = (rect.x.max(0) as usize) / TILE_CLEAN_SIZE;
        let ty0 = (rect.y.max(0) as usize) / TILE_CLEAN_SIZE;
        let tx1 = (((rect.x + rect.w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let ty1 = (((rect.y + rect.h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let tx1 = tx1.min(tiles_x - 1);
        let ty1 = ty1.min(tiles_y - 1);
        if tx0 > tx1 || ty0 > ty1 {
            return;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let index = ty * tiles_x + tx;
                if let Some(word) = bits.get_mut(index / 64) {
                    *word &= !(1u64 << (index % 64));
                }
            }
        }
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_color0_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.color0, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_depth_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.depth, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_stencil_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.stencil, self.tiles_x, self.tiles_y, rect);
    }

    fn invalidate_color0(&mut self) {
        self.color0.fill(0);
    }

    fn invalidate_depth(&mut self) {
        self.depth.fill(0);
    }

    fn invalidate_stencil(&mut self) {
        self.stencil.fill(0);
    }

    fn invalidate_all(&mut self) {
        self.invalidate_color0();
        self.invalidate_depth();
        self.invalidate_stencil();
    }
}

/// One 8x8 Hi-Z depth block: 16 f32 bounds as four quads so copies vectorize.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
struct HzBlock([Lane4; 4]);

impl HzBlock {
    #[inline(always)]
    fn splat(value: f32) -> Self {
        Self([Lane4::splat_f32(value); 4])
    }

    #[inline(always)]
    fn from_f32s(v: [f32; 16]) -> Self {
        let [a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3] = v;
        Self([
            Lane4::from_f32s(a0, a1, a2, a3),
            Lane4::from_f32s(b0, b1, b2, b3),
            Lane4::from_f32s(c0, c1, c2, c3),
            Lane4::from_f32s(d0, d1, d2, d3),
        ])
    }

    #[inline(always)]
    fn to_f32s(self) -> [f32; 16] {
        let a = self.0[0].to_f32s();
        let b = self.0[1].to_f32s();
        let c = self.0[2].to_f32s();
        let d = self.0[3].to_f32s();
        [
            a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ]
    }
}

/// Off-screen framebuffer with up to `MAX_MRT_OUTPUTS` color planes, depth and stencil.
#[derive(Clone, Debug)]
pub struct RenderTarget {
    pub width: u32,
    pub height: u32,
    /// Color attachments; slot 0 is the primary plane and is always allocated.
    pub colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS],
    pub depth: Option<Vec<f32>>,
    pub stencil: Option<Vec<u8>>,
    /// Which grid tiles of each plane still equal a clear value.
    pub clean: TileClean,
    /// Per-frame dirty bitset on the same 32x32 grid: a set bit means the frame wrote
    /// that tile, so a host can upload only the bounding rectangle.
    frame_dirty: Vec<u64>,
    /// Persistent conservative max depth per 8x8 block of each 32x32 grid tile.
    hiz_blocks: Vec<HzBlock>,
    /// Bit `i` set when `hiz_blocks[i]` bounds every depth pixel of tile `i`.
    hiz_valid: Vec<u64>,
}

impl RenderTarget {
    /// Zero-sized target with no planes, used as a placeholder for an incomplete FBO.
    pub(crate) fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            colors: core::array::from_fn(|_| None),
            depth: None,
            stencil: None,
            clean: TileClean::default(),
            frame_dirty: Vec::new(),
            hiz_blocks: Vec::new(),
            hiz_valid: Vec::new(),
        }
    }

    /// Fresh Hi-Z storage: every block bound is the depth clear value `1.0`.
    fn hiz_fresh(width: u32, height: u32) -> (Vec<HzBlock>, Vec<u64>) {
        let (tiles_x, tiles_y) = TileClean::grid(width, height);
        let blocks = vec![HzBlock::splat(1.0); tiles_x * tiles_y];
        let valid = vec![!0u64; TileClean::words(tiles_x, tiles_y)];
        (blocks, valid)
    }

    /// No Hi-Z storage, for a target that allocated no depth plane.
    fn hiz_none() -> (Vec<HzBlock>, Vec<u64>) {
        (Vec::new(), Vec::new())
    }

    /// Marks every grid tile's Hi-Z bound as the whole-plane clear value.
    fn set_hiz_all(&mut self, value: f32) {
        self.hiz_valid.fill(!0);
        self.hiz_blocks.fill(HzBlock::splat(value));
    }

    /// Allocates a target, rejecting either dimension above `MAX_TARGET_DIM` (0x0 allowed).
    pub fn new(
        width: u32,
        height: u32,
        has_depth: bool,
        has_stencil: bool,
    ) -> Result<Self, &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        let count = plane_len(width, height, 1);
        let mut colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS] = core::array::from_fn(|_| None);
        colors[0] = Some(ColorPlane::new_rgba8(width, height));
        let mut clean = TileClean::default();
        clean.reset(width, height, true, has_depth, has_stencil);
        let frame_dirty = vec![!0u64; Self::frame_dirty_words(width, height)];
        let (hiz_blocks, hiz_valid) = if has_depth {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        Ok(Self {
            width,
            height,
            colors,
            depth: if has_depth {
                Some(vec![1.0; count])
            } else {
                None
            },
            stencil: if has_stencil {
                Some(vec![0; count])
            } else {
                None
            },
            clean,
            frame_dirty,
            hiz_blocks,
            hiz_valid,
        })
    }

    /// Allocates `formats.len()` color planes with the exact per-attachment storage format.
    /// An empty slice allocates a depth/stencil-only target, as a depth-only FBO needs.
    pub fn with_colors(
        width: u32,
        height: u32,
        formats: &[ColorFormat],
        has_depth: bool,
        has_stencil: bool,
    ) -> Result<Self, &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        if formats.len() > MAX_MRT_OUTPUTS {
            return Err("render target has too many color planes");
        }
        let colors: [Option<ColorPlane>; MAX_MRT_OUTPUTS] =
            core::array::from_fn(|i| formats.get(i).map(|f| f.allocate(width, height)));
        let count = plane_len(width, height, 1);
        let color0_f32 = matches!(formats.first(), Some(ColorFormat::Rgba32F));
        let color0 = matches!(formats.first(), Some(ColorFormat::Rgba8)) || color0_f32;
        let mut clean = TileClean::fresh(width, height, color0, has_depth, has_stencil);
        clean.color0_f32 = color0_f32;
        clean.color0_f32_val = [0; 4];
        let frame_dirty = vec![!0u64; Self::frame_dirty_words(width, height)];
        let (hiz_blocks, hiz_valid) = if has_depth {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        Ok(Self {
            width,
            height,
            colors,
            depth: if has_depth {
                Some(vec![1.0; count])
            } else {
                None
            },
            stencil: if has_stencil {
                Some(vec![0; count])
            } else {
                None
            },
            clean,
            frame_dirty,
            hiz_blocks,
            hiz_valid,
        })
    }

    /// Reallocates every existing plane at the new size; contents are reset.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("render target dimensions exceed MAX_TARGET_DIM");
        }
        if width == self.width && height == self.height {
            return Ok(());
        }
        for slot in &mut self.colors {
            let Some(plane) = slot else { continue };
            let format = plane.format();
            *plane = format.allocate(width, height);
        }
        let count = plane_len(width, height, 1);
        if self.depth.is_some() {
            self.depth = Some(vec![1.0; count]);
        }
        if self.stencil.is_some() {
            self.stencil = Some(vec![0; count]);
        }
        self.width = width;
        self.height = height;
        let (color0, color0_f32) = match self.colors.first() {
            Some(Some(ColorPlane::Rgba8(px))) => (!px.srgb, false),
            Some(Some(ColorPlane::Rgba32F(_))) => (true, true),
            _ => (false, false),
        };
        self.clean.reset(
            width,
            height,
            color0,
            self.depth.is_some(),
            self.stencil.is_some(),
        );
        self.clean.color0_f32 = color0_f32;
        self.clean.color0_f32_val = [0; 4];
        self.frame_dirty.clear();
        self.frame_dirty
            .resize(Self::frame_dirty_words(width, height), !0u64);
        let (hiz_blocks, hiz_valid) = if self.depth.is_some() {
            Self::hiz_fresh(width, height)
        } else {
            Self::hiz_none()
        };
        self.hiz_blocks = hiz_blocks;
        self.hiz_valid = hiz_valid;
        Ok(())
    }

    /// Bytes retained by all color, depth and stencil planes.
    pub fn byte_size(&self) -> usize {
        let colors: usize = self
            .colors
            .iter()
            .flatten()
            .map(ColorPlane::byte_size)
            .sum();
        let depth = self.depth.as_ref().map_or(0, |d| d.len() * 4);
        let stencil = self.stencil.as_ref().map_or(0, Vec::len);
        colors + depth + stencil
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the color clear value.
    pub fn is_color0_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_color0_tile_clean(tx, ty)
    }

    /// The packed linear RGBA8 value every clean color tile holds.
    pub fn clear_color0_val(&self) -> [u8; 4] {
        self.clean.color0_val
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the depth clear value.
    pub fn is_depth_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_depth_tile_clean(tx, ty)
    }

    /// The depth value every clean depth tile holds.
    pub fn clear_depth_val(&self) -> f32 {
        self.clean.depth_val
    }

    /// Conservative max depth per 8x8 block of the 32x32 grid tile at (`tx`, `ty`), or
    /// `None` when no trustworthy bound is known. A clean tile holds exactly the clear value.
    pub(crate) fn tile_hiz_max(&self, tx: usize, ty: usize) -> Option<[f32; 16]> {
        if self.is_depth_tile_clean(tx, ty) {
            return Some(HzBlock::splat(self.clear_depth_val()).to_f32s());
        }
        let (tiles_x, _) = TileClean::grid(self.width, self.height);
        let index = ty.checked_mul(tiles_x)?.checked_add(tx)?;
        let word = *self.hiz_valid.get(index / 64)?;
        if (word >> (index % 64)) & 1 == 0 {
            return None;
        }
        self.hiz_blocks.get(index).map(|block| block.to_f32s())
    }

    /// Stores a bound that covers every depth pixel of grid tile (`tx`, `ty`) and marks it valid.
    pub(crate) fn set_tile_hiz_max(&mut self, tx: usize, ty: usize, blocks: [f32; 16]) {
        let (tiles_x, _) = TileClean::grid(self.width, self.height);
        let Some(index) = ty.checked_mul(tiles_x).and_then(|i| i.checked_add(tx)) else {
            return;
        };
        let Some(slot) = self.hiz_blocks.get_mut(index) else {
            return;
        };
        *slot = HzBlock::from_f32s(blocks);
        if let Some(word) = self.hiz_valid.get_mut(index / 64) {
            *word |= 1u64 << (index % 64);
        }
    }

    /// Drops the bound for grid tile (`tx`, `ty`), after a draw that could raise its depth.
    pub(crate) fn invalidate_tile_hiz(&mut self, tx: usize, ty: usize) {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        let Some(index) = ty.checked_mul(tiles_x).and_then(|i| i.checked_add(tx)) else {
            return;
        };
        if index >= tiles_x.saturating_mul(tiles_y) {
            return;
        }
        if let Some(word) = self.hiz_valid.get_mut(index / 64) {
            *word &= !(1u64 << (index % 64));
        }
    }

    /// Drops every tile bound, after a mutation that can change depth arbitrarily.
    pub(crate) fn invalidate_hiz(&mut self) {
        self.hiz_valid.fill(0);
    }

    /// True when the 32x32 grid tile at (`tx`, `ty`) still equals the stencil clear value.
    pub fn is_stencil_tile_clean(&self, tx: usize, ty: usize) -> bool {
        self.clean.is_stencil_tile_clean(tx, ty)
    }

    /// The stencil value every clean stencil tile holds.
    pub fn clear_stencil_val(&self) -> u8 {
        self.clean.stencil_val
    }

    /// True while a whole-plane depth clear still has not written the backing plane.
    pub fn is_depth_deferred(&self) -> bool {
        self.clean.depth_deferred
    }

    /// True while a whole-plane stencil clear still has not written the backing plane.
    pub fn is_stencil_deferred(&self) -> bool {
        self.clean.stencil_deferred
    }

    /// Forgets every clean tile, after a mutation that is not a whole-plane clear.
    pub fn invalidate_all_clean(&mut self) {
        self.materialize_all();
        self.clean.invalidate_all();
        self.invalidate_hiz();
    }

    /// Writes the deferred depth clear value into every tile that is still clean.
    /// Tiles a draw already stored hold valid backing rows, so only clean ones are filled.
    pub fn materialize_depth(&mut self) {
        if !self.clean.depth_deferred {
            return;
        }
        let value = self.clean.depth_val;
        let (w, h) = (self.width, self.height);
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        let clean = &self.clean.depth;
        if let Some(buf) = self.depth.as_mut() {
            if TileClean::all_clean(clean, tiles_x, tiles_y) {
                let len = w as usize * h as usize;
                if let Some(plane) = buf.get_mut(..len) {
                    fill_f32_span(plane, value);
                }
            } else {
                fill_clean_tiles(buf, w, h, tiles_x, tiles_y, clean, value);
            }
        }
        self.clean.depth_deferred = false;
    }

    /// Writes the deferred stencil clear value into every tile that is still clean.
    pub fn materialize_stencil(&mut self) {
        if !self.clean.stencil_deferred {
            return;
        }
        let value = self.clean.stencil_val;
        let (w, h) = (self.width, self.height);
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        let clean = &self.clean.stencil;
        if let Some(buf) = self.stencil.as_mut() {
            if TileClean::all_clean(clean, tiles_x, tiles_y) {
                let len = w as usize * h as usize;
                if let Some(plane) = buf.get_mut(..len) {
                    plane.fill(value);
                }
            } else {
                fill_clean_tiles(buf, w, h, tiles_x, tiles_y, clean, value);
            }
        }
        self.clean.stencil_deferred = false;
    }

    /// Materializes both deferred scalar planes.
    pub fn materialize_all(&mut self) {
        self.materialize_depth();
        self.materialize_stencil();
    }

    /// Fills the clean depth tiles a pixel rect touches, before a read or a store.
    pub fn materialize_depth_rect(&mut self, rect: Rect) {
        if !self.clean.depth_deferred {
            return;
        }
        let value = self.clean.depth_val;
        let (w, h) = (self.width, self.height);
        let clean = &self.clean.depth;
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        if let Some(buf) = self.depth.as_mut() {
            fill_clean_tiles_in_rect(buf, w, h, tiles_x, tiles_y, clean, rect, value);
        }
    }

    /// Fills the clean stencil tiles a pixel rect touches, before a read or a store.
    pub fn materialize_stencil_rect(&mut self, rect: Rect) {
        if !self.clean.stencil_deferred {
            return;
        }
        let value = self.clean.stencil_val;
        let (w, h) = (self.width, self.height);
        let clean = &self.clean.stencil;
        let (tiles_x, tiles_y) = (self.clean.tiles_x, self.clean.tiles_y);
        if let Some(buf) = self.stencil.as_mut() {
            fill_clean_tiles_in_rect(buf, w, h, tiles_x, tiles_y, clean, rect, value);
        }
    }

    /// Records that `rect` no longer holds the color clear value.
    pub fn mark_color0_dirty(&mut self, rect: Rect) {
        self.clean.mark_color0_dirty(rect);
        self.mark_frame_dirty(rect);
    }

    /// Records that `rect` no longer holds the depth clear value.
    pub fn mark_depth_dirty(&mut self, rect: Rect) {
        self.clean.mark_depth_dirty(rect);
    }

    /// Records that `rect` no longer holds the stencil clear value.
    pub fn mark_stencil_dirty(&mut self, rect: Rect) {
        self.clean.mark_stencil_dirty(rect);
    }

    /// Words in the per-frame dirty bitset for a `width` x `height` target.
    fn frame_dirty_words(width: u32, height: u32) -> usize {
        let (tiles_x, tiles_y) = TileClean::grid(width, height);
        TileClean::words(tiles_x, tiles_y)
    }

    /// Marks every 32x32 tile the top-down `rect` touches as written this frame.
    pub fn mark_frame_dirty(&mut self, rect: Rect) {
        self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
    }

    /// Marks every tile a top-down `(x, y, w, h)` rect touches; scalar args avoid an ABI slot.
    fn mark_frame_dirty_xywh(&mut self, x: i32, y: i32, w: i32, h: i32) {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        if tiles_x == 0 || tiles_y == 0 || w <= 0 || h <= 0 {
            return;
        }
        let tx0 = (x.max(0) as usize) / TILE_CLEAN_SIZE;
        let ty0 = (y.max(0) as usize) / TILE_CLEAN_SIZE;
        let tx1 = (((x + w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let ty1 = (((y + h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let tx1 = tx1.min(tiles_x - 1);
        let ty1 = ty1.min(tiles_y - 1);
        if tx0 > tx1 || ty0 > ty1 {
            return;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let index = ty * tiles_x + tx;
                if let Some(word) = self.frame_dirty.get_mut(index / 64) {
                    *word |= 1u64 << (index % 64);
                }
            }
        }
    }

    /// Marks every tile dirty, for a mutation that can touch the whole plane.
    pub fn mark_frame_dirty_all(&mut self) {
        self.frame_dirty.fill(!0u64);
    }

    /// Resets the per-frame dirty bitset after the frame's writes were consumed.
    pub fn clear_frame_dirty_tiles(&mut self) {
        self.frame_dirty.fill(0);
    }

    /// Top-down `[x, y, w, h]` enclosing every dirty 32x32 tile, or `None` when none is set.
    pub fn frame_dirty_rect(&self) -> Option<[u32; 4]> {
        let (tiles_x, tiles_y) = TileClean::grid(self.width, self.height);
        if tiles_x == 0 || tiles_y == 0 {
            return None;
        }
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let index = ty * tiles_x + tx;
                let Some(word) = self.frame_dirty.get(index / 64) else {
                    continue;
                };
                if (word >> (index % 64)) & 1 == 0 {
                    continue;
                }
                min_x = min_x.min(tx);
                min_y = min_y.min(ty);
                max_x = max_x.max(tx);
                max_y = max_y.max(ty);
            }
        }
        if min_x == usize::MAX {
            return None;
        }
        let width = self.width as usize;
        let height = self.height as usize;
        let x0 = (min_x * TILE_CLEAN_SIZE).min(width);
        let y0 = (min_y * TILE_CLEAN_SIZE).min(height);
        let x1 = ((max_x + 1) * TILE_CLEAN_SIZE).min(width);
        let y1 = ((max_y + 1) * TILE_CLEAN_SIZE).min(height);
        Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
    }

    /// Forces the primary plane's alpha channel opaque, for `alpha: false` contexts.
    pub fn force_opaque_alpha(&mut self) {
        match self.colors.first_mut().and_then(Option::as_mut) {
            Some(ColorPlane::Rgba8(bytes)) => {
                fill_alpha_255(&mut bytes.bytes);
                if !bytes.srgb {
                    // Every pixel's alpha is now 255, so a clean tile keeps its RGB value.
                    self.clean.color0_val[3] = 255;
                }
            }
            Some(ColorPlane::Rgba32F(floats)) => {
                for alpha in floats.iter_mut().skip(3).step_by(4) {
                    *alpha = 1.0;
                }
                self.clean.invalidate_color0();
            }
            None => {}
        }
        self.mark_frame_dirty_all();
    }

    /// Forces the primary plane's alpha opaque inside a top-down `rect`, for `alpha: false` blits.
    pub fn force_opaque_alpha_rect(&mut self, rect: Rect) {
        let width = self.width;
        let height = self.height;
        if !rect_fits_plane(width, height, rect) {
            return;
        }
        let Some(plane) = self.colors.first_mut().and_then(Option::as_mut) else {
            return;
        };
        match plane {
            ColorPlane::Rgba8(bytes) => {
                for y in rect.y..rect.y + rect.h {
                    let (start, end) = row_span(width, rect, y, 4);
                    let Some(row) = bytes.get_mut(start..end) else {
                        continue;
                    };
                    fill_alpha_255(row);
                }
            }
            ColorPlane::Rgba32F(floats) => {
                Self::force_opaque_alpha_rect_f32(floats, width, rect);
            }
        }
        // Only part of the plane changed, so no whole-tile clear value survives.
        self.clean.invalidate_color0();
        self.mark_frame_dirty(rect);
    }

    /// Forces the alpha of every RGBA32F pixel inside `rect` to 1.0.
    #[inline(never)]
    fn force_opaque_alpha_rect_f32(floats: &mut [f32], width: u32, rect: Rect) {
        for y in rect.y..rect.y + rect.h {
            let (start, end) = row_span(width, rect, y, 4);
            let Some(row) = floats.get_mut(start..end) else {
                continue;
            };
            for px in row.chunks_exact_mut(4) {
                if let Some(alpha) = px.get_mut(3) {
                    *alpha = 1.0;
                }
            }
        }
    }

    /// Converts a WebGL bottom-left scissor rect to a clamped top-down pixel rect.
    pub fn gl_scissor_to_topdown(&self, scissor: Option<Rect>) -> Rect {
        let full = Rect {
            x: 0,
            y: 0,
            w: self.width as i32,
            h: self.height as i32,
        };
        let Some(s) = scissor else { return full };
        if s.is_empty() {
            return Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            };
        }
        let w = self.width as i64;
        let h = self.height as i64;
        let gx0 = s.x as i64;
        let gx1 = gx0 + s.w as i64;
        let gy0 = s.y as i64;
        let gy1 = gy0 + s.h as i64;
        // GL y grows upward; top-down rows grow downward from `height`.
        let ty0 = h - gy1;
        let ty1 = h - gy0;
        let x0 = gx0.clamp(0, w);
        let x1 = gx1.clamp(0, w);
        let y0 = ty0.clamp(0, h);
        let y1 = ty1.clamp(0, h);
        Rect {
            x: x0 as i32,
            y: y0 as i32,
            w: (x1 - x0).max(0) as i32,
            h: (y1 - y0).max(0) as i32,
        }
    }

    /// Clears every allocated color attachment inside the scissor, honoring the mask.
    pub fn clear_color(&mut self, rgba: [f32; 4], mask: [bool; 4], gl_scissor: Option<Rect>) {
        for attachment in 0..self.colors.len() {
            if self.colors[attachment].is_some() {
                self.clear_color_attachment(attachment, rgba, mask, gl_scissor);
            }
        }
    }

    /// Clears one color attachment, as `glClearBufferfv(COLOR, index, ...)` does.
    pub fn clear_color_attachment(
        &mut self,
        attachment: usize,
        rgba: [f32; 4],
        mask: [bool; 4],
        gl_scissor: Option<Rect>,
    ) {
        if mask == [false; 4] {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let whole = mask == [true; 4] && is_full_rect(self.width, self.height, rect);
        let kind: usize = match self.colors.get(attachment) {
            Some(Some(ColorPlane::Rgba8(px))) if !px.srgb && mask == [true; 4] => 0,
            Some(Some(ColorPlane::Rgba32F(_))) => 1,
            _ => 2,
        };
        COLOR_CLEAR[kind](self, attachment, rgba, mask, rect, whole);
    }

    /// Clears one RGBA32F attachment, skipping a whole-plane clear at the stored clean value.
    #[inline(never)]
    fn clear_color_attachment_rgba32f(
        &mut self,
        attachment: usize,
        rgba: [f32; 4],
        mask: [bool; 4],
        rect: Rect,
        whole: bool,
    ) {
        let width = self.width;
        let height = self.height;
        let bits = rgba.map(f32::to_bits);
        let skip = attachment == 0
            && mask == [true; 4]
            && whole
            && self.clean.color0_all_clean_f32(width, height, bits);
        {
            let Some(Some(ColorPlane::Rgba32F(buf))) = self.colors.get_mut(attachment) else {
                return;
            };
            if !skip {
                clear_color_rgba32f(buf, width, height, rect, rgba, mask);
            }
        }
        if attachment == 0 && !skip {
            if mask == [true; 4] && whole {
                self.clean.set_color0_all_f32(width, height, bits);
            } else {
                self.clean.invalidate_color0();
            }
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
    }

    /// Common unmasked linear RGBA8 clear: fill the rect and update tile state.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn clear_color_rgba8_common(
        &mut self,
        attachment: usize,
        width: u32,
        height: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        packed: u32,
        whole: bool,
    ) {
        let packed = packed.to_le_bytes();
        if attachment == 0 && whole && self.clean.color0_all_clean_u8(width, height, packed) {
            self.mark_frame_dirty_xywh(x, y, w, h);
            return;
        }
        let rect = Rect { x, y, w, h };
        let Some(Some(ColorPlane::Rgba8(px))) = self.colors.get_mut(attachment) else {
            return;
        };
        if attachment == 0 && whole {
            self.clean.set_color0_all(width, height, packed);
        }
        fill_rgba8_rect(&mut px.bytes, width, height, rect, packed);
        if attachment == 0 && !whole {
            self.clean.invalidate_color0();
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(x, y, w, h);
    }

    /// Outlined non-common color clear: masked, sRGB, RGBA32F, or missing planes.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn clear_color_attachment_slow(
        &mut self,
        attachment: usize,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        mask: [bool; 4],
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        whole: bool,
    ) {
        let rgba = [r, g, b, a];
        let rect = Rect { x, y, w, h };
        let width = self.width;
        let height = self.height;
        let mut color0_clean = None;
        {
            let Some(Some(plane)) = self.colors.get_mut(attachment) else {
                return;
            };
            match plane {
                ColorPlane::Rgba8(px) if px.srgb => {
                    // An sRGB plane stores encoded RGB, so a linear clear must encode too.
                    clear_color_rgba8_srgb(&mut px.bytes, width, height, rect, rgba, mask);
                }
                ColorPlane::Rgba8(px) => {
                    let packed = rgba.map(to_u8);
                    if mask == [true; 4] {
                        fill_rgba8_rect(&mut px.bytes, width, height, rect, packed);
                        if whole {
                            color0_clean = Some(packed);
                        }
                    } else {
                        clear_color_rgba8_masked(&mut px.bytes, width, height, rect, packed, mask);
                    }
                }
                ColorPlane::Rgba32F(buf) => {
                    clear_color_rgba32f(buf, width, height, rect, rgba, mask)
                }
            }
        }
        if attachment == 0 {
            match color0_clean {
                Some(val) => self.clean.set_color0_all(width, height, val),
                None => self.clean.invalidate_color0(),
            }
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(x, y, w, h);
    }

    /// Clears depth to `depth` (clamped to 0..1) when `depth_mask` is set.
    pub fn clear_depth(&mut self, depth: f32, depth_mask: bool, gl_scissor: Option<Rect>) {
        if !depth_mask {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let width = self.width;
        let height = self.height;
        if self.depth.is_none() || !rect_fits_plane(width, height, rect) {
            return;
        }
        if gl_scissor.is_none() {
            // A whole-plane clear only records the value; `load_tile` fills clean tiles from
            // it and `materialize_depth` writes the backing plane when a reader needs it.
            self.clean.set_depth_all(width, height, depth);
            self.clean.depth_deferred = true;
            let value = self.clean.depth_val;
            self.set_hiz_all(value);
            return;
        }
        let clamped = depth.clamp(0.0, 1.0);
        let all_clean =
            TileClean::all_clean(&self.clean.depth, self.clean.tiles_x, self.clean.tiles_y)
                && clamped.to_bits() == self.clean.depth_val.to_bits();
        self.materialize_depth();
        if !all_clean {
            if let Some(buf) = self.depth.as_mut() {
                fill_plane_f32(buf, width, height, rect, clamped);
            }
        }
        self.clean.invalidate_depth();
        self.invalidate_hiz();
    }

    /// Clears stencil to `val`, writing only the bits in `write_mask`.
    pub fn clear_stencil(&mut self, val: u8, write_mask: u8, gl_scissor: Option<Rect>) {
        if write_mask == 0 {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let width = self.width;
        let height = self.height;
        if self.stencil.is_none() || !rect_fits_plane(width, height, rect) {
            return;
        }
        if gl_scissor.is_none() && write_mask == 0xFF {
            // A whole-plane clear only records the value; see `clear_depth`.
            self.clean.set_stencil_all(width, height, val);
            self.clean.stencil_deferred = true;
            return;
        }
        self.materialize_stencil();
        let Some(buf) = self.stencil.as_mut() else {
            return;
        };
        if write_mask == 0xFF {
            fill_plane(buf, width, height, rect.x, rect.y, rect.w, rect.h, val);
        } else {
            clear_stencil_masked(buf, width, rect.x, rect.y, rect.w, rect.h, val, write_mask);
        }
        self.clean.invalidate_stencil();
    }

    /// Reads an attachment into RGBA8 bytes in WebGL order (bottom row first).
    pub fn read_pixels_rgba8(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
    ) -> Vec<u8> {
        self.read_pixels_rgba8_aligned(attachment, gl_x, gl_y, w, h, 4)
    }

    /// Reads RGBA8 with `GL_PACK_ALIGNMENT` row padding (1, 2, 4 or 8 bytes).
    pub fn read_pixels_rgba8_aligned(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
        pack_alignment: usize,
    ) -> Vec<u8> {
        if w <= 0 || h <= 0 {
            return Vec::new();
        }
        let Some(row_bytes) = (w as usize).checked_mul(4) else {
            return Vec::new();
        };
        let stride = align_up(row_bytes, pack_alignment);
        let Some(len) = stride.checked_mul(h as usize) else {
            return Vec::new();
        };
        let mut out = vec![0; len];
        let Some(Some(plane)) = self.colors.get(attachment) else {
            return out;
        };
        let tw = self.width as i64;
        let th = self.height as i64;
        let row_stride = self.width as usize;
        // Clamp the column range once; out-of-range columns stay zero in `out`.
        let x0 = (gl_x as i64).max(0);
        let x1 = (gl_x as i64 + w as i64).min(tw);
        let copy_w = (x1 - x0).max(0) as usize;
        if copy_w == 0 {
            return out;
        }
        let dst_x = (x0 - gl_x as i64) as usize;
        for row in 0..h as usize {
            let gl_row = gl_y as i64 + row as i64;
            let ty = th - 1 - gl_row;
            if !(0..th).contains(&ty) {
                continue;
            }
            let src_start = ty as usize * row_stride + x0 as usize;
            let out_start = row * stride + dst_x * 4;
            match plane {
                ColorPlane::Rgba8(buf) => {
                    let src = buf.bytes.get(src_start * 4..(src_start + copy_w) * 4);
                    let dst = out.get_mut(out_start..out_start + copy_w * 4);
                    let (Some(src), Some(dst)) = (src, dst) else {
                        continue;
                    };
                    dst.copy_from_slice(src);
                }
                ColorPlane::Rgba32F(buf) => {
                    for col in 0..copy_w {
                        let src = src_start + col;
                        let Some(px) = buf.get(src * 4..src * 4 + 4) else {
                            continue;
                        };
                        let Some(px) = <&[f32; 4]>::try_from(px).ok() else {
                            continue;
                        };
                        let dst = out_start + col * 4;
                        let Some(dst) = out.get_mut(dst..dst + 4) else {
                            continue;
                        };
                        let bytes = [to_u8(px[0]), to_u8(px[1]), to_u8(px[2]), to_u8(px[3])];
                        for (dst_byte, value) in dst.iter_mut().zip(bytes) {
                            *dst_byte = value;
                        }
                    }
                }
            }
        }
        out
    }

    /// Reads raw RGBA f32 values, preserving values above 1.0, with pack row padding.
    pub fn read_pixels_rgba32f(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
        pack_alignment: usize,
    ) -> Vec<f32> {
        if w <= 0 || h <= 0 {
            return Vec::new();
        }
        let Some(row_bytes) = (w as usize).checked_mul(16) else {
            return Vec::new();
        };
        let stride_bytes = align_up(row_bytes, pack_alignment);
        let stride = stride_bytes / 4;
        let Some(len) = stride.checked_mul(h as usize) else {
            return Vec::new();
        };
        let mut out = vec![0.0f32; len];
        let Some(Some(plane)) = self.colors.get(attachment) else {
            return out;
        };
        let tw = self.width as i64;
        let th = self.height as i64;
        let row_stride = self.width as usize;
        let x0 = (gl_x as i64).max(0);
        let x1 = (gl_x as i64 + w as i64).min(tw);
        let copy_w = (x1 - x0).max(0) as usize;
        if copy_w == 0 {
            return out;
        }
        let dst_x = (x0 - gl_x as i64) as usize;
        for row in 0..h as usize {
            let gl_row = gl_y as i64 + row as i64;
            let ty = th - 1 - gl_row;
            if !(0..th).contains(&ty) {
                continue;
            }
            let src_start = ty as usize * row_stride + x0 as usize;
            let out_start = row * stride + dst_x * 4;
            for col in 0..copy_w {
                let rgba = plane.read_rgba(src_start + col);
                let dst = out_start + col * 4;
                let Some(dst) = out.get_mut(dst..dst + 4) else {
                    continue;
                };
                for (slot, value) in dst.iter_mut().zip(rgba) {
                    *slot = value;
                }
            }
        }
        out
    }

    /// Copies/scales `src` into this target, honoring flips, filtering and scissor.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_color_from(
        &mut self,
        src: &RenderTarget,
        src_att: usize,
        dst_att: usize,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        linear: bool,
        gl_scissor: Option<Rect>,
    ) {
        if dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0 {
            return;
        }
        let Some(src_plane) = src.colors.get(src_att).and_then(Option::as_ref) else {
            return;
        };
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let region = dst_topdown_region(self.width, self.height, dst_gl_rect).intersect(scissor);
        if region.is_empty() {
            return;
        }
        self.clean.invalidate_color0();
        self.mark_frame_dirty(region);
        let dst_width = self.width;
        let dst_height = self.height;
        let src_width = src.width;
        let src_height = src.height;
        let Some(Some(dst_plane)) = self.colors.get_mut(dst_att).map(Option::as_mut) else {
            return;
        };
        let src_dims = (src_width, src_height);
        let dst_dims = (dst_width, dst_height);
        // A linear 1:1 unflipped copy samples exact texel centres, so the row copy is exact.
        let same_size = src_gl_rect[2] > 0
            && src_gl_rect[3] > 0
            && src_gl_rect[2] == dst_gl_rect[2]
            && src_gl_rect[3] == dst_gl_rect[3];
        let mut args = BlitArgs {
            src: src_plane,
            dst: dst_plane,
            src_dims,
            dst_dims,
            src_gl_rect,
            dst_gl_rect,
            region,
            linear,
        };
        if !linear || same_size {
            let kind: usize = match (&*args.src, &*args.dst) {
                (ColorPlane::Rgba8(s), ColorPlane::Rgba8(d)) if s.srgb == d.srgb => 0,
                (ColorPlane::Rgba32F(_), ColorPlane::Rgba8(d)) if !d.srgb => 1,
                (ColorPlane::Rgba32F(_), ColorPlane::Rgba32F(_)) => 2,
                _ => 3,
            };
            if COLOR_BLIT_1TO1[kind](&mut args) {
                return;
            }
        }
        let fallback: usize = match (args.src, &*args.dst) {
            (ColorPlane::Rgba8(s), ColorPlane::Rgba8(d)) if !s.srgb && !d.srgb => {
                if linear {
                    0
                } else {
                    2
                }
            }
            _ => 3,
        };
        if COLOR_BLIT_FALLBACK[fallback](&mut args) {
            return;
        }
        let general: usize = match (args.src, &*args.dst) {
            (ColorPlane::Rgba8(s), ColorPlane::Rgba8(d)) if !s.srgb && !d.srgb => {
                if args.linear {
                    1
                } else {
                    2
                }
            }
            _ => 3,
        };
        COLOR_BLIT_FALLBACK[general](&mut args);
    }

    /// Copies the depth plane from `src` through both GL rects, nearest-sampled and scissored.
    pub fn blit_depth_from(
        &mut self,
        src: &RenderTarget,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        gl_scissor: Option<Rect>,
    ) {
        let Some(src_depth) = src.depth.as_deref() else {
            return;
        };
        let (width, height) = (self.width, self.height);
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let Some(region) = blit_region(width, height, dst_gl_rect, scissor) else {
            return;
        };
        self.materialize_depth();
        self.clean.invalidate_depth();
        self.invalidate_hiz();
        let Some(dst_depth) = self.depth.as_mut() else {
            return;
        };
        blit_scalar_plane(
            src_depth,
            (src.width, src.height),
            dst_depth,
            (width, height),
            src_gl_rect,
            dst_gl_rect,
            region,
        );
    }

    /// Copies the stencil plane from `src` through both GL rects, nearest-sampled and scissored.
    pub fn blit_stencil_from(
        &mut self,
        src: &RenderTarget,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        gl_scissor: Option<Rect>,
    ) {
        let Some(src_stencil) = src.stencil.as_deref() else {
            return;
        };
        let (width, height) = (self.width, self.height);
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let Some(region) = blit_region(width, height, dst_gl_rect, scissor) else {
            return;
        };
        self.materialize_stencil();
        self.clean.invalidate_stencil();
        let Some(dst_stencil) = self.stencil.as_mut() else {
            return;
        };
        blit_scalar_plane(
            src_stencil,
            (src.width, src.height),
            dst_stencil,
            (width, height),
            src_gl_rect,
            dst_gl_rect,
            region,
        );
    }

    /// Reads `w` x `h` texels of one color plane as `format`/`ty`, honoring the PACK state.
    /// Rows come back in GL bottom-up order; the `Err` value is the GL error to raise.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_typed(
        &self,
        plane: usize,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        format: u32,
        ty: u32,
        pack_alignment: u32,
        pack_row_length: u32,
        pack_skip_pixels: u32,
        pack_skip_rows: u32,
    ) -> Result<Vec<u8>, u32> {
        self.read_pixels_typed_capped(
            plane,
            x,
            y,
            w,
            h,
            format,
            ty,
            pack_alignment,
            pack_row_length,
            pack_skip_pixels,
            pack_skip_rows,
            MAX_READ_PIXELS_BYTES,
        )
    }

    /// `read_pixels_typed` with an explicit byte budget checked before any allocation.
    /// Both the unpacked pixel count and the packed layout must fit `max_bytes`.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_typed_capped(
        &self,
        plane: usize,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        format: u32,
        ty: u32,
        pack_alignment: u32,
        pack_row_length: u32,
        pack_skip_pixels: u32,
        pack_skip_rows: u32,
        max_bytes: usize,
    ) -> Result<Vec<u8>, u32> {
        let Some((channels, integer)) = read_format(format) else {
            return Err(INVALID_ENUM);
        };
        let Some(kind) = ReadKind::from_gl(ty) else {
            return Err(INVALID_ENUM);
        };
        if integer != kind.is_integer() {
            return Err(INVALID_OPERATION);
        }
        if w == 0 || h == 0 {
            return Ok(Vec::new());
        }
        let pixel_bytes = channels * kind.component_bytes();
        let budget = max_bytes as u64;
        // The texel count is checked on its own: a tiny PACK_ROW_LENGTH would otherwise make
        // the packed size look affordable while the loop still walks `w * h` texels.
        let texels = u64::from(w) * u64::from(h);
        if checked_mul_u64(texels, pixel_bytes as u64).ok_or(INVALID_VALUE)? > budget {
            return Err(OUT_OF_MEMORY);
        }
        // Layout math runs in u64 so a 32-bit target cannot wrap before the cap check.
        let align = u64::from(pack_alignment).max(1);
        let row_texels = u64::from(if pack_row_length > 0 {
            pack_row_length
        } else {
            w
        });
        let row_bytes = row_texels * pixel_bytes as u64;
        let stride = align_up_u64(row_bytes, align);
        let rows = u64::from(pack_skip_rows) + u64::from(h);
        let total = checked_mul_u64(stride, rows).ok_or(INVALID_VALUE)?;
        // The last texel must land inside the buffer, which also rejects a PACK_SKIP_PIXELS
        // that walks past PACK_ROW_LENGTH instead of silently dropping it.
        let last_col = u64::from(pack_skip_pixels) + u64::from(w);
        let last_base = checked_mul_u64(rows - 1, stride).ok_or(INVALID_VALUE)?;
        let last_end = last_base
            .checked_add(last_col * pixel_bytes as u64)
            .ok_or(INVALID_VALUE)?;
        if total > budget {
            return Err(OUT_OF_MEMORY);
        }
        if last_end > total {
            return Err(INVALID_VALUE);
        }
        let (total, stride) = (total as usize, stride as usize);
        let Some(Some(plane)) = self.colors.get(plane) else {
            return Ok(vec![0u8; total]);
        };
        let plane_w = self.width as i64;
        let plane_h = self.height as i64;
        let stride_px = self.width as usize;
        if format == GL_RGBA && kind == ReadKind::UnitByte {
            if let ColorPlane::Rgba8(px) = plane {
                let full_len = (self.width as usize)
                    .checked_mul(self.height as usize)
                    .and_then(|n| n.checked_mul(4));
                if full_len.is_some_and(|len| len <= px.bytes.len()) {
                    if let Some(out) = read_rgba8_tight(
                        px.as_bytes(),
                        plane_w,
                        plane_h,
                        x,
                        y,
                        w,
                        h,
                        pack_skip_pixels,
                        pack_skip_rows,
                        stride,
                        total,
                    ) {
                        return Ok(out);
                    }
                    let mut out = vec![0u8; total];
                    copy_rgba8_read_rows(
                        px.as_bytes(),
                        &mut out,
                        plane_w,
                        plane_h,
                        x,
                        y,
                        w,
                        h,
                        pack_skip_pixels as usize,
                        pack_skip_rows as usize,
                        stride,
                    );
                    return Ok(out);
                }
            }
        }
        let mut out = vec![0u8; total];
        let float_plane = plane.format() == ColorFormat::Rgba32F;
        for row in 0..h as usize {
            // GL row `y + row` counts up from the bottom, while plane rows count down.
            let ty_idx = plane_h - 1 - (i64::from(y) + row as i64);
            if !(0..plane_h).contains(&ty_idx) {
                continue;
            }
            let row_start = (pack_skip_rows as usize + row) * stride;
            for col in 0..w as usize {
                let gl_col = i64::from(x) + col as i64;
                if !(0..plane_w).contains(&gl_col) {
                    continue;
                }
                let idx = ty_idx as usize * stride_px + gl_col as usize;
                let at = row_start + (pack_skip_pixels as usize + col) * pixel_bytes;
                let Some(slot) = out.get_mut(at..at + pixel_bytes) else {
                    continue;
                };
                write_texel(kind, plane, float_plane, idx, channels, slot);
            }
        }
        Ok(out)
    }

    /// Primary color plane as RGBA8 bytes, when slot 0 is an 8-bit plane.
    pub fn primary_rgba8(&self) -> Option<&[u8]> {
        match self.colors[0].as_ref()? {
            ColorPlane::Rgba8(v) => Some(v.as_bytes()),
            ColorPlane::Rgba32F(_) => None,
        }
    }

    /// Copies only the source rect into a scratch target so a same-target blit cannot alias.
    pub fn snapshot_rect(
        &self,
        attachment: usize,
        src_gl_rect: [i32; 4],
    ) -> Option<(Self, [i32; 4])> {
        let plane = self.colors.get(attachment)?.as_ref()?;
        let region = dst_topdown_region(self.width, self.height, src_gl_rect);
        if region.is_empty() {
            return None;
        }
        let bw = region.w as u32;
        let bh = region.h as u32;
        let mut temp = Self::with_colors(bw, bh, &[plane.format()], false, false).ok()?;
        let src_gl = [
            region.x,
            self.height as i32 - (region.y + region.h),
            region.w,
            region.h,
        ];
        temp.blit_color_from(
            self,
            attachment,
            0,
            src_gl,
            [0, 0, region.w, region.h],
            false,
            None,
        );
        let translated = [
            src_gl_rect[0] - src_gl[0],
            src_gl_rect[1] - src_gl[1],
            src_gl_rect[2],
            src_gl_rect[3],
        ];
        Some((temp, translated))
    }

    /// Bytes a `snapshot_rect` of `src_gl_rect` would allocate after clamping to the plane.
    pub fn snapshot_byte_size(&self, attachment: usize, src_gl_rect: [i32; 4]) -> Option<usize> {
        let plane = self.colors.get(attachment)?.as_ref()?;
        let region = dst_topdown_region(self.width, self.height, src_gl_rect);
        if region.is_empty() {
            return None;
        }
        let texels = (region.w as usize).saturating_mul(region.h as usize);
        Some(texels.saturating_mul(plane.format().bytes_per_pixel()))
    }
}

/// Clear-kernel dispatch: a runtime-indexed table keeps wasm-opt's single-caller inliner
/// from pulling the masked/sRGB path into the RGBA8 and RGBA32F clear frames.
type ColorClearFn = for<'a> fn(&'a mut RenderTarget, usize, [f32; 4], [bool; 4], Rect, bool);

const COLOR_CLEAR: [ColorClearFn; 3] =
    [clear_kernel_rgba8, clear_kernel_rgba32f, clear_kernel_slow];

fn clear_kernel_rgba8(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    _mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    let packed = u32::from_le_bytes(rgba.map(to_u8));
    let (width, height) = (target.width, target.height);
    target.clear_color_rgba8_common(
        attachment, width, height, rect.x, rect.y, rect.w, rect.h, packed, whole,
    );
}

fn clear_kernel_rgba32f(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    target.clear_color_attachment_rgba32f(attachment, rgba, mask, rect, whole);
}

fn clear_kernel_slow(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    target.clear_color_attachment_slow(
        attachment, rgba[0], rgba[1], rgba[2], rgba[3], mask, rect.x, rect.y, rect.w, rect.h, whole,
    );
}

/// Bounding top-down pixel rect of a GL rect, clamped to `width` x `height`.
pub(crate) fn dst_topdown_region(width: u32, height: u32, gl_rect: [i32; 4]) -> Rect {
    let gx0 = gl_rect[0] as i64;
    let gx1 = gx0 + gl_rect[2] as i64;
    let gy0 = gl_rect[1] as i64;
    let gy1 = gy0 + gl_rect[3] as i64;
    let (gx0, gx1) = (gx0.min(gx1), gx0.max(gx1));
    let (gy0, gy1) = (gy0.min(gy1), gy0.max(gy1));
    let x0 = gx0.clamp(0, width as i64);
    let x1 = gx1.clamp(0, width as i64);
    let y0 = (height as i64 - gy1).clamp(0, height as i64);
    let y1 = (height as i64 - gy0).clamp(0, height as i64);
    Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: (x1 - x0).max(0) as i32,
        h: (y1 - y0).max(0) as i32,
    }
}

/// Arguments shared by every color blit kernel reached through the dispatch tables.
struct BlitArgs<'a> {
    src: &'a ColorPlane,
    dst: &'a mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    linear: bool,
}

/// Blit-kernel dispatch: runtime-indexed tables keep wasm-opt's single-caller inliner from
/// folding the scaled and generic kernels into `blit_color_from`.
type ColorBlitFn = for<'a, 'b> fn(&'a mut BlitArgs<'b>) -> bool;

const COLOR_BLIT_1TO1: [ColorBlitFn; 4] = [
    blit_kernel_1to1_rgba8,
    blit_kernel_1to1_rgba32f_to_rgba8,
    blit_kernel_1to1_rgba32f_to_rgba32f,
    blit_kernel_none,
];

const COLOR_BLIT_FALLBACK: [ColorBlitFn; 4] = [
    blit_kernel_rgba8_linear_2x,
    blit_kernel_scaled_rgba8_linear,
    blit_kernel_scaled_rgba8_nearest,
    blit_kernel_generic,
];

fn blit_kernel_none(_args: &mut BlitArgs<'_>) -> bool {
    false
}

fn blit_kernel_1to1_rgba8(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let (region, src) = (args.region, args.src);
    blit_1to1_rgba8(
        src,
        &mut *args.dst,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_1to1_rgba32f_to_rgba8(args: &mut BlitArgs<'_>) -> bool {
    if args.linear {
        return false;
    }
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let ColorPlane::Rgba32F(src) = args.src else {
        return false;
    };
    let ColorPlane::Rgba8(dst) = &mut *args.dst else {
        return false;
    };
    if dst.srgb {
        return false;
    }
    blit_1to1_rgba32f_to_rgba8(
        src,
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_1to1_rgba32f_to_rgba32f(args: &mut BlitArgs<'_>) -> bool {
    if args.linear {
        return false;
    }
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let ColorPlane::Rgba32F(src) = args.src else {
        return false;
    };
    let ColorPlane::Rgba32F(dst) = &mut *args.dst else {
        return false;
    };
    blit_1to1_rgba32f_to_rgba32f(
        src,
        dst,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_rgba8_linear_2x(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if src.srgb || dst.srgb {
        return false;
    }
    blit_linear_2x_if_exact(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_scaled_rgba8_linear(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if src.srgb || dst.srgb {
        return false;
    }
    blit_scaled_rgba8_linear(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    );
    true
}

fn blit_kernel_scaled_rgba8_nearest(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if src.srgb || dst.srgb {
        return false;
    }
    blit_scaled_rgba8_nearest(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    );
    true
}

fn blit_kernel_generic(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let (region, linear, src) = (args.region, args.linear, args.src);
    blit_color_from_generic(
        src,
        &mut *args.dst,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
        linear,
    );
    true
}

/// Copies an unscaled, unflipped RGBA32F rect into linear RGBA8 row by row.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_1to1_rgba32f_to_rgba8(
    src: &[f32],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    if !blit_1to1_bounds_ok(src_dims, dst_dims, src_gl_rect, dst_gl_rect) {
        return false;
    }
    let src_rect = dst_topdown_region(src_dims.0, src_dims.1, src_gl_rect);
    let dst_rect = dst_topdown_region(dst_dims.0, dst_dims.1, dst_gl_rect);
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    let src_x = src_rect.x as usize + (region.x - dst_rect.x) as usize;
    let span = region.w as usize * 4;
    for py in region.y..region.y + region.h {
        let src_y = src_rect.y as usize + (py - dst_rect.y) as usize;
        let src_start = (src_y * src_stride + src_x) * 4;
        let dst_start = (py as usize * dst_stride + region.x as usize) * 4;
        let Some(src_row) = src.get(src_start..src_start + span) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + span) else {
            return false;
        };
        pack_rgba32f_row_to_rgba8(src_row, dst_row);
    }
    true
}

/// Copies an unscaled, unflipped RGBA32F rect row by row, preserving every float bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_1to1_rgba32f_to_rgba32f(
    src: &[f32],
    dst: &mut [f32],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    if !blit_1to1_bounds_ok(src_dims, dst_dims, src_gl_rect, dst_gl_rect) {
        return false;
    }
    let src_rect = dst_topdown_region(src_dims.0, src_dims.1, src_gl_rect);
    let dst_rect = dst_topdown_region(dst_dims.0, dst_dims.1, dst_gl_rect);
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    let src_x = src_rect.x as usize + (region.x - dst_rect.x) as usize;
    let span = region.w as usize * 4;
    for py in region.y..region.y + region.h {
        let src_y = src_rect.y as usize + (py - dst_rect.y) as usize;
        let src_start = (src_y * src_stride + src_x) * 4;
        let dst_start = (py as usize * dst_stride + region.x as usize) * 4;
        let Some(src_row) = src.get(src_start..src_start + span) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + span) else {
            return false;
        };
        dst_row.copy_from_slice(src_row);
    }
    true
}

/// True when both GL rects are positive, equal-sized and inside their planes.
fn blit_1to1_bounds_ok(
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
) -> bool {
    let (sw, sh) = (src_gl_rect[2], src_gl_rect[3]);
    if sw <= 0 || sh <= 0 || sw != dst_gl_rect[2] || sh != dst_gl_rect[3] {
        return false;
    }
    if !rect_in_bounds(src_dims.0, src_dims.1, src_gl_rect)
        || !rect_in_bounds(dst_dims.0, dst_dims.1, dst_gl_rect)
    {
        return false;
    }
    let src_rect = dst_topdown_region(src_dims.0, src_dims.1, src_gl_rect);
    let dst_rect = dst_topdown_region(dst_dims.0, dst_dims.1, dst_gl_rect);
    rect_fits_plane(src_dims.0, src_dims.1, src_rect)
        && rect_fits_plane(dst_dims.0, dst_dims.1, dst_rect)
}

/// Packs RGBA32F texels into linear RGBA8 bytes, four pixels per SIMD step.
#[inline(never)]
fn pack_rgba32f_row_to_rgba8(src: &[f32], dst: &mut [u8]) {
    let (src_chunks, src_tail) = src.as_chunks::<16>();
    let (dst_chunks, dst_tail) = dst.as_chunks_mut::<16>();
    for (chunk, out) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        let p0 = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let p1 = [chunk[4], chunk[5], chunk[6], chunk[7]];
        let p2 = [chunk[8], chunk[9], chunk[10], chunk[11]];
        let p3 = [chunk[12], chunk[13], chunk[14], chunk[15]];
        *out = pack_rgba8_quad_simd(p0, p1, p2, p3);
    }
    let (src_pixels, _) = src_tail.as_chunks::<4>();
    let (dst_pixels, _) = dst_tail.as_chunks_mut::<4>();
    for (px, out) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
        *out = [to_u8(px[0]), to_u8(px[1]), to_u8(px[2]), to_u8(px[3])];
    }
}

/// Packs four RGBA32F pixels into sixteen RGBA8 bytes with the scalar `to_u8` rounding.
#[inline(always)]
fn pack_rgba8_quad_simd(p0: [f32; 4], p1: [f32; 4], p2: [f32; 4], p3: [f32; 4]) -> [u8; 16] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let r = Lane4::from_f32s(p0[0], p1[0], p2[0], p3[0]);
        let g = Lane4::from_f32s(p0[1], p1[1], p2[1], p3[1]);
        let b = Lane4::from_f32s(p0[2], p1[2], p2[2], p3[2]);
        let a = Lane4::from_f32s(p0[3], p1[3], p2[3], p3[3]);
        let scale = f32x4_splat(255.0);
        let half = f32x4_splat(0.5);
        let ri = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(r.0, scale), half));
        let gi = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(g.0, scale), half));
        let bi = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(b.0, scale), half));
        let ai = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(a.0, scale), half));
        let rg = i16x8_narrow_i32x4(ri, gi);
        let ba = i16x8_narrow_i32x4(bi, ai);
        let planar = u8x16_narrow_i16x8(rg, ba);
        let px =
            i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar);
        let q0 = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        let q1 = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        let q2 = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        let q3 = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
        [
            q0[0], q0[1], q0[2], q0[3], q1[0], q1[1], q1[2], q1[3], q2[0], q2[1], q2[2], q2[3],
            q3[0], q3[1], q3[2], q3[3],
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        [
            to_u8(p0[0]),
            to_u8(p0[1]),
            to_u8(p0[2]),
            to_u8(p0[3]),
            to_u8(p1[0]),
            to_u8(p1[1]),
            to_u8(p1[2]),
            to_u8(p1[3]),
            to_u8(p2[0]),
            to_u8(p2[1]),
            to_u8(p2[2]),
            to_u8(p2[3]),
            to_u8(p3[0]),
            to_u8(p3[1]),
            to_u8(p3[2]),
            to_u8(p3[3]),
        ]
    }
}

/// Copies an unscaled, unflipped RGBA8 rect row by row; false when it does not apply.
#[inline(never)]
fn blit_1to1_rgba8(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let (sw, sh) = (src_gl_rect[2], src_gl_rect[3]);
    if sw <= 0 || sh <= 0 || sw != dst_gl_rect[2] || sh != dst_gl_rect[3] {
        return false;
    }
    // The row copy is only safe when both whole rects lie inside their planes; a rect that
    // overflows the source must fall through to the bounds-checked sampler path.
    if !rect_in_bounds(src_dims.0, src_dims.1, src_gl_rect)
        || !rect_in_bounds(dst_dims.0, dst_dims.1, dst_gl_rect)
    {
        return false;
    }
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (src_plane, dst_plane) else {
        return false;
    };
    // A raw row copy is only valid between planes that share one byte encoding.
    if src.srgb != dst.srgb {
        return false;
    }
    let src_rect = dst_topdown_region(src_dims.0, src_dims.1, src_gl_rect);
    let dst_rect = dst_topdown_region(dst_dims.0, dst_dims.1, dst_gl_rect);
    if !rect_fits_plane(src_dims.0, src_dims.1, src_rect)
        || !rect_fits_plane(dst_dims.0, dst_dims.1, dst_rect)
    {
        return false;
    }
    // `region` lies inside both rects, so each row span stays in bounds.
    let cols = region.w as usize * 4;
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    let src_x = src_rect.x as usize + (region.x - dst_rect.x) as usize;
    for py in region.y..region.y + region.h {
        let src_y = src_rect.y as usize + (py - dst_rect.y) as usize;
        let src_start = (src_y * src_stride + src_x) * 4;
        let dst_start = (py as usize * dst_stride + region.x as usize) * 4;
        let Some(src_row) = src.bytes.get(src_start..src_start + cols) else {
            return false;
        };
        let Some(dst_row) = dst.bytes.get_mut(dst_start..dst_start + cols) else {
            return false;
        };
        dst_row.copy_from_slice(src_row);
    }
    true
}

/// Generic per-pixel color blit; out of line so the common RGBA8 paths stay small.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_color_from_generic(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    linear: bool,
) {
    let (src_width, src_height) = src_dims;
    let (dst_width, dst_height) = dst_dims;
    let sx = src_gl_rect[0] as f32;
    let sy = src_gl_rect[1] as f32;
    let sw = src_gl_rect[2] as f32;
    let sh = src_gl_rect[3] as f32;
    let dx = dst_gl_rect[0] as f32;
    let dy = dst_gl_rect[1] as f32;
    let dw = dst_gl_rect[2] as f32;
    let dh = dst_gl_rect[3] as f32;
    let row_stride = dst_width as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_height as f32 - py as f32 - 0.5;
        let v = (gl_y - dy) / dh;
        let src_td_y = src_height as f32 - (sy + v * sh);
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let u = (gl_x - dx) / dw;
            let src_td_x = sx + u * sw;
            let rgba = if linear {
                sample_bilinear(src_plane, src_width, src_height, src_td_x, src_td_y)
            } else {
                sample_nearest(src_plane, src_width, src_height, src_td_x, src_td_y)
            };
            let idx = py as usize * row_stride + px as usize;
            dst_plane.write_rgba(idx, rgba, [true; 4]);
        }
    }
}

/// One destination column's linear source tap: left texel, right weight in `0..=256`.
#[derive(Clone, Copy)]
struct LinearTap {
    x0: i32,
    wx1: u16,
    interior: bool,
}

/// Exact per-column linear source tap matching `sample_bilinear`, quantized to `0..=256`.
fn blit_linear_x_taps(
    region_x: i32,
    width: i32,
    src_w: i32,
    sx: f32,
    dx: f32,
    sw: f32,
    dw: f32,
) -> Vec<LinearTap> {
    (0..width)
        .map(|i| {
            let gl_x = (region_x + i) as f32 + 0.5;
            let cx = sx + ((gl_x - dx) / dw) * sw - 0.5;
            let x0f = cx.floor();
            let x0 = x0f as i32;
            let fx = (cx - x0f).clamp(0.0, 1.0);
            let wx1 = (fx * 256.0 + 0.5) as u16;
            LinearTap {
                x0,
                wx1,
                interior: x0 >= 0 && x0 + 1 < src_w,
            }
        })
        .collect()
}

/// One destination column's nearest source texel, as a byte offset when in bounds.
#[derive(Clone, Copy)]
struct NearestTap {
    off: usize,
    valid: bool,
}

/// Exact per-column source texel matching `sample_nearest`.
fn blit_nearest_x_taps(
    region_x: i32,
    width: i32,
    src_w: i32,
    sx: f32,
    dx: f32,
    sw: f32,
    dw: f32,
) -> Vec<NearestTap> {
    (0..width)
        .map(|i| {
            let gl_x = (region_x + i) as f32 + 0.5;
            let xi = (sx + ((gl_x - dx) / dw) * sw).floor() as i32;
            let valid = xi >= 0 && xi < src_w;
            NearestTap {
                off: xi.max(0) as usize * 4,
                valid,
            }
        })
        .collect()
}

/// One top-down RGBA8 source row as bytes, or `None` when `y` is outside the plane.
fn rgba8_row(bytes: &[u8], width: i32, height: i32, y: i64, stride_bytes: usize) -> Option<&[u8]> {
    if width <= 0 || y < 0 || y >= i64::from(height) {
        return None;
    }
    let start = y as usize * stride_bytes;
    bytes.get(start..start + stride_bytes)
}

/// One source texel with `sample_texel`'s transparent-black out-of-bounds result.
#[inline(always)]
fn rgba8_texel(row: Option<&[u8]>, x: i64, width: i64) -> [u8; 4] {
    if x < 0 || x >= width {
        return [0; 4];
    }
    let Some(row) = row else { return [0; 4] };
    rgba8_pixel_at(row, x as usize * 4)
}

/// One 4-byte texel at a byte offset, or transparent black when the slice is short.
#[inline(always)]
fn rgba8_pixel_at(row: &[u8], at: usize) -> [u8; 4] {
    let Some(px) = row.get(at..at + 4) else {
        return [0; 4];
    };
    let Ok(px) = <&[u8; 4]>::try_from(px) else {
        return [0; 4];
    };
    *px
}

/// Loads two adjacent RGBA8 texels at byte offset `at` as one little-endian word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn rgba8_pair_word(row: &[u8], at: usize) -> Option<u64> {
    let bytes = row.get(at..at + 8)?;
    let word = <&[u8; 8]>::try_from(bytes).ok()?;
    Some(u64::from_le_bytes(*word))
}

/// Fixed-point bilinear blend matching the SIMD pair kernel's rounding exactly.
#[inline(always)]
fn blend_fixed_rgba8(
    c00: [u8; 4],
    c10: [u8; 4],
    c01: [u8; 4],
    c11: [u8; 4],
    wx1: u16,
    wy1: u16,
) -> [u8; 4] {
    let wx1 = u32::from(wx1);
    let wy1 = u32::from(wy1);
    let (wx0, wy0) = (256 - wx1, 256 - wy1);
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let top = (u32::from(c00[ch]) * wx0 + u32::from(c10[ch]) * wx1 + 128) >> 8;
        let bot = (u32::from(c01[ch]) * wx0 + u32::from(c11[ch]) * wx1 + 128) >> 8;
        out[ch] = ((top * wy0 + bot * wy1 + 128) >> 8) as u8;
    }
    out
}

/// One scalar linear output pixel, using `rgba8_texel`'s transparent-black edges.
#[cold]
#[inline(never)]
fn blit_linear_pixel(
    row0: Option<&[u8]>,
    row1: Option<&[u8]>,
    tap: LinearTap,
    wy1: u16,
    src_w_i: i64,
) -> [u8; 4] {
    if tap.interior {
        if let (Some(r0), Some(r1)) = (row0, row1) {
            let at = tap.x0 as usize * 4;
            let c00 = rgba8_pixel_at(r0, at);
            let c10 = rgba8_pixel_at(r0, at + 4);
            let c01 = rgba8_pixel_at(r1, at);
            let c11 = rgba8_pixel_at(r1, at + 4);
            return blend_fixed_rgba8(c00, c10, c01, c11, tap.wx1, wy1);
        }
    }
    let x0 = i64::from(tap.x0);
    let x1 = x0 + 1;
    let c00 = rgba8_texel(row0, x0, src_w_i);
    let c10 = rgba8_texel(row0, x1, src_w_i);
    let c01 = rgba8_texel(row1, x0, src_w_i);
    let c11 = rgba8_texel(row1, x1, src_w_i);
    blend_fixed_rgba8(c00, c10, c01, c11, tap.wx1, wy1)
}

/// Fixed-point bilinear blend of two destination pixels in one 128-bit step.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_pair_rgba8(a0: u64, b0: u64, a1: u64, b1: u64, wx1_a: u16, wx1_b: u16, wy1: u16) -> u64 {
    let v0 = u64x2(a0, b0);
    let v1 = u64x2(a1, b1);
    let t0 = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v0, v0));
    let t1 = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v0, v0));
    let b0v = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v1, v1));
    let b1v = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v1, v1));
    let pair_w = u32::from(wx1_a) | (u32::from(wx1_b) << 16);
    let w = i32x4_splat(pair_w as i32);
    let wx1 = i16x8_shuffle::<0, 0, 0, 0, 1, 1, 1, 1>(w, w);
    let c256 = i16x8_splat(256);
    let wx0 = i16x8_sub(c256, wx1);
    let round = i16x8_splat(128);
    let top = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(t0, wx0), i16x8_mul(t1, wx1)), round),
        8,
    );
    let bot = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(b0v, wx0), i16x8_mul(b1v, wx1)), round),
        8,
    );
    let wy = i16x8_splat(wy1 as i16);
    let wy0 = i16x8_sub(c256, wy);
    let vert = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(top, wy0), i16x8_mul(bot, wy)), round),
        8,
    );
    let bytes = u8x16_narrow_i16x8(vert, vert);
    u64x2_extract_lane::<0>(bytes)
}

/// Scalar horizontal tap for the exact 2x path, matching the fixed-point blend.
#[inline(always)]
fn linear_2x_h_pixel(left: [u8; 4], right: [u8; 4], wx1: u32) -> [u8; 4] {
    let wx0 = 256 - wx1;
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let sum = u32::from(left[ch]) * wx0 + u32::from(right[ch]) * wx1 + 128;
        out[ch] = (sum >> 8) as u8;
    }
    out
}

/// Scalar vertical tap for the exact 2x path, matching the fixed-point blend.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn linear_2x_v_pixel(top: [u8; 4], bot: [u8; 4], wy1: u32) -> [u8; 4] {
    let wy0 = 256 - wy1;
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let sum = u32::from(top[ch]) * wy0 + u32::from(bot[ch]) * wy1 + 128;
        out[ch] = (sum >> 8) as u8;
    }
    out
}

/// Edge-row vertical tap for the exact 2x path: weight 192 with a black neighbour.
#[inline(always)]
fn linear_2x_single_pixel(horiz: [u8; 4]) -> [u8; 4] {
    let mut out = [0u8; 4];
    for ch in 0..4 {
        out[ch] = ((u32::from(horiz[ch]) * 192 + 128) >> 8) as u8;
    }
    out
}

/// Horizontal blend of two destination pixels in one u16x8 step for exact 2x.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_h_u16x8(prev: u32, cur: u32, next: u32, wx0: v128, wx1: v128, round: v128) -> v128 {
    let words = i32x4(prev as i32, cur as i32, cur as i32, next as i32);
    let left = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(words, words));
    let right = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(words, words));
    let sum = i16x8_add(
        i16x8_add(i16x8_mul(left, wx0), i16x8_mul(right, wx1)),
        round,
    );
    u16x8_shr(sum, 8)
}

/// Vertical blend of two horizontal u16x8 rows into one u64 pixel pair.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_v_u64(top: v128, bot: v128, wy0: v128, wy1: v128, round: v128) -> u64 {
    let sum = i16x8_add(i16x8_add(i16x8_mul(top, wy0), i16x8_mul(bot, wy1)), round);
    let vert = u16x8_shr(sum, 8);
    u64x2_extract_lane::<0>(u8x16_narrow_i16x8(vert, vert))
}

/// Edge-row vertical tap in u16x8: weight 192 with a black neighbour.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_single_u64(top: v128, w192: v128, round: v128) -> u64 {
    let sum = i16x8_add(i16x8_mul(top, w192), round);
    let vert = u16x8_shr(sum, 8);
    u64x2_extract_lane::<0>(u8x16_narrow_i16x8(vert, vert))
}

/// Writes the horizontal pair for the last odd interior source pixel of an exact 2x row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn linear_2x_odd_h_pair(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    let cur_idx = src_w - 2;
    let prev = linear_2x_row_word(row, cur_idx - 1);
    let cur = linear_2x_row_word(row, cur_idx);
    let next = linear_2x_row_word(row, cur_idx + 1);
    let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
    let wx0 = i16x8_sub(i16x8_splat(256), wx1);
    let round = i16x8_splat(128);
    linear_2x_store16(out, linear_2x_h_u16x8(prev, cur, next, wx0, wx1, round));
}

/// One RGBA8 texel from a source row, or transparent black when out of range.
#[inline(always)]
fn linear_2x_row_texel(row: &[u8], index: usize) -> [u8; 4] {
    let at = index * 4;
    let Some(px) = row.get(at..at + 4) else {
        return [0; 4];
    };
    let Ok(px) = <&[u8; 4]>::try_from(px) else {
        return [0; 4];
    };
    *px
}

/// One little-endian RGBA8 texel word from a source row, or zero when out of range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_row_word(row: &[u8], index: usize) -> u32 {
    let at = index * 4;
    let Some(word) = row.get(at..at + 4) else {
        return 0;
    };
    let Ok(word) = <&[u8; 4]>::try_from(word) else {
        return 0;
    };
    u32::from_le_bytes(*word)
}

/// Horizontal blend of four destination pixels from four source texels in two u16x8 vectors.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_h4_row(v: v128, wx0: v128, wx1: v128, round: v128) -> (v128, v128) {
    let a = u16x8_extend_low_u8x16(v);
    let b = u16x8_extend_high_u8x16(v);
    let m = i16x8_shuffle::<4, 5, 6, 7, 8, 9, 10, 11>(a, b);
    let h0 = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(a, wx0), i16x8_mul(m, wx1)), round),
        8,
    );
    let h1 = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(m, wx0), i16x8_mul(b, wx1)), round),
        8,
    );
    (h0, h1)
}

/// Stores one 16-byte vector as two little-endian `u64` halves of a 16-byte chunk.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_store16(out: &mut [u8; 16], bytes: v128) {
    let (halves, _) = out.as_chunks_mut::<8>();
    halves[0] = u64x2_extract_lane::<0>(bytes).to_le_bytes();
    halves[1] = u64x2_extract_lane::<1>(bytes).to_le_bytes();
}

/// Writes the horizontal edge pixels of one source row for exact 2x: left, then right pair.
#[inline(never)]
fn linear_2x_row_h_edges(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    if src_w == 1 {
        linear_2x_row_h_edges_slow(row, src_w, out);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let right_at = (src_w - 2) * 4;
        let left = row.get(0..8).and_then(|s| <&[u8; 8]>::try_from(s).ok());
        let right = row
            .get(right_at..right_at + 8)
            .and_then(|s| <&[u8; 8]>::try_from(s).ok());
        if let (Some(left), Some(right)) = (left, right) {
            let v = u64x2(u64::from_le_bytes(*left), u64::from_le_bytes(*right));
            let l = u16x8_extend_low_u8x16(v);
            let r = u16x8_extend_high_u8x16(v);
            let zero = i16x8_splat(0);
            let round = i16x8_splat(128);
            let w192 = i16x8_splat(192);
            let w64 = i16x8_splat(64);
            let t0_dup = i16x8_shuffle::<0, 1, 2, 3, 0, 1, 2, 3>(l, l);
            let t1_hi = i16x8_shuffle::<0, 1, 2, 3, 12, 13, 14, 15>(zero, l);
            let left_pair = u16x8_shr(
                i16x8_add(
                    i16x8_add(i16x8_mul(t0_dup, w192), i16x8_mul(t1_hi, w64)),
                    round,
                ),
                8,
            );
            let last_dup = i16x8_shuffle::<4, 5, 6, 7, 4, 5, 6, 7>(r, r);
            let prev_lo = i16x8_shuffle::<0, 1, 2, 3, 8, 9, 10, 11>(r, zero);
            let right_pair = u16x8_shr(
                i16x8_add(
                    i16x8_add(i16x8_mul(last_dup, w192), i16x8_mul(prev_lo, w64)),
                    round,
                ),
                8,
            );
            linear_2x_store16(out, u8x16_narrow_i16x8(left_pair, right_pair));
            return;
        }
    }
    linear_2x_row_h_edges_slow(row, src_w, out);
}

/// Scalar horizontal edge pixels for exact 2x: single width and short-row fallback.
#[cfg_attr(all(target_arch = "wasm32", target_feature = "simd128"), cold)]
#[inline(never)]
fn linear_2x_row_h_edges_slow(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    if src_w == 1 {
        let p = linear_2x_single_pixel(linear_2x_row_texel(row, 0));
        *out = [
            p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1],
            p[2], p[3],
        ];
        return;
    }
    let black = [0u8; 4];
    let first = linear_2x_row_texel(row, 0);
    let second = linear_2x_row_texel(row, 1);
    let before_last = linear_2x_row_texel(row, src_w - 2);
    let last = linear_2x_row_texel(row, src_w - 1);
    let p0 = linear_2x_h_pixel(black, first, 192);
    let p1 = linear_2x_h_pixel(first, second, 64);
    let p2 = linear_2x_h_pixel(before_last, last, 192);
    let p3 = linear_2x_h_pixel(last, black, 64);
    *out = [
        p0[0], p0[1], p0[2], p0[3], p1[0], p1[1], p1[2], p1[3], p2[0], p2[1], p2[2], p2[3], p3[0],
        p3[1], p3[2], p3[3],
    ];
}

/// Splits a 16-byte edge block into its two little-endian pixel-pair words.
#[inline(always)]
fn linear_2x_edge_words(edges: &[u8; 16]) -> (u64, u64) {
    let (halves, _) = edges.as_chunks::<8>();
    (u64::from_le_bytes(halves[0]), u64::from_le_bytes(halves[1]))
}

/// Writes the left and right 8-byte edge pixel pairs into one destination row.
#[inline(always)]
fn linear_2x_store_edge_words(dst: &mut [u8], left: u64, right: u64) {
    let (chunks, _) = dst.as_chunks_mut::<8>();
    if let Some(first) = chunks.first_mut() {
        *first = left.to_le_bytes();
    }
    if let Some(last) = chunks.last_mut() {
        *last = right.to_le_bytes();
    }
}

/// Horizontal and edge-row vertical blend of one source row for exact 2x.
fn linear_2x_row_single(row: &[u8], dst_row: &mut [u8], src_w: usize) {
    let mut edges = [0u8; 16];
    linear_2x_row_h_edges(row, src_w, &mut edges);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let (lo_word, hi_word) = linear_2x_edge_words(&edges);
        let v = u64x2(lo_word, hi_word);
        let lo = u16x8_extend_low_u8x16(v);
        let hi = u16x8_extend_high_u8x16(v);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let vlo = u16x8_shr(i16x8_add(i16x8_mul(lo, w192), round), 8);
        let vhi = u16x8_shr(i16x8_add(i16x8_mul(hi, w192), round), 8);
        let bytes = u8x16_narrow_i16x8(vlo, vhi);
        linear_2x_store_edge_words(
            dst_row,
            u64x2_extract_lane::<0>(bytes),
            u64x2_extract_lane::<1>(bytes),
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut out = [0u8; 16];
        for (slot, &value) in out.iter_mut().zip(edges.iter()) {
            *slot = ((u32::from(value) * 192 + 128) >> 8) as u8;
        }
        let (lo_word, hi_word) = linear_2x_edge_words(&out);
        linear_2x_store_edge_words(dst_row, lo_word, hi_word);
    }
    let interior = src_w.saturating_sub(2);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
        let wx0 = i16x8_sub(i16x8_splat(256), wx1);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let pairs = interior / 2;
        if pairs > 0 {
            let (src_chunks, _) = row.as_chunks::<8>();
            let Some(src_chunks) = src_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(tail) = dst_row.get_mut(8..) else {
                return;
            };
            let (dst_chunks, _) = tail.as_chunks_mut::<16>();
            let Some(dst_slice) = dst_chunks.get_mut(..pairs) else {
                return;
            };
            let src_windows = src_chunks.windows(2);
            for (pair, out) in src_windows.zip(dst_slice.iter_mut()) {
                let v = u64x2(u64::from_le_bytes(pair[0]), u64::from_le_bytes(pair[1]));
                let (h0, h1) = linear_2x_h4_row(v, wx0, wx1, round);
                let v0 = u16x8_shr(i16x8_add(i16x8_mul(h0, w192), round), 8);
                let v1 = u16x8_shr(i16x8_add(i16x8_mul(h1, w192), round), 8);
                linear_2x_store16(out, u8x16_narrow_i16x8(v0, v1));
            }
        }
        if interior & 1 != 0 {
            let mut h_bytes = [0u8; 16];
            linear_2x_odd_h_pair(row, src_w, &mut h_bytes);
            let (h_lo, h_hi) = linear_2x_edge_words(&h_bytes);
            let h = u64x2(h_lo, h_hi);
            let at = 8 + 16 * pairs;
            if let Some(slot) = dst_row.get_mut(at..at + 8) {
                slot.copy_from_slice(&linear_2x_single_u64(h, w192, round).to_le_bytes());
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if interior > 0 {
            let mut prev = linear_2x_row_texel(row, 0);
            let mut cur = linear_2x_row_texel(row, 1);
            let (interior_chunks, _) = dst_row[8..].as_chunks_mut::<8>();
            for (i, out) in interior_chunks.iter_mut().take(interior).enumerate() {
                let next = linear_2x_row_texel(row, i + 2);
                let even = linear_2x_single_pixel(linear_2x_h_pixel(prev, cur, 192));
                let odd = linear_2x_single_pixel(linear_2x_h_pixel(cur, next, 64));
                *out = [
                    even[0], even[1], even[2], even[3], odd[0], odd[1], odd[2], odd[3],
                ];
                prev = cur;
                cur = next;
            }
        }
    }
}

/// Horizontal and vertical blend of two adjacent source rows for exact 2x.
fn linear_2x_row_pair(top: &[u8], bot: &[u8], dst_a: &mut [u8], dst_b: &mut [u8], src_w: usize) {
    let mut top_edges = [0u8; 16];
    let mut bot_edges = [0u8; 16];
    linear_2x_row_h_edges(top, src_w, &mut top_edges);
    linear_2x_row_h_edges(bot, src_w, &mut bot_edges);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let (top_lo, top_hi) = linear_2x_edge_words(&top_edges);
        let (bot_lo, bot_hi) = linear_2x_edge_words(&bot_edges);
        let top_v = u64x2(top_lo, top_hi);
        let bot_v = u64x2(bot_lo, bot_hi);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let w64 = i16x8_splat(64);
        let tl = u16x8_extend_low_u8x16(top_v);
        let th = u16x8_extend_high_u8x16(top_v);
        let bl = u16x8_extend_low_u8x16(bot_v);
        let bh = u16x8_extend_high_u8x16(bot_v);
        let al = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(tl, w192), i16x8_mul(bl, w64)), round),
            8,
        );
        let ah = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(th, w192), i16x8_mul(bh, w64)), round),
            8,
        );
        let bl_out = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(tl, w64), i16x8_mul(bl, w192)), round),
            8,
        );
        let bh_out = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(th, w64), i16x8_mul(bh, w192)), round),
            8,
        );
        let a_bytes = u8x16_narrow_i16x8(al, ah);
        let b_bytes = u8x16_narrow_i16x8(bl_out, bh_out);
        linear_2x_store_edge_words(
            dst_a,
            u64x2_extract_lane::<0>(a_bytes),
            u64x2_extract_lane::<1>(a_bytes),
        );
        linear_2x_store_edge_words(
            dst_b,
            u64x2_extract_lane::<0>(b_bytes),
            u64x2_extract_lane::<1>(b_bytes),
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut a_edges = [0u8; 16];
        let mut b_edges = [0u8; 16];
        for i in 0..16 {
            let t = u32::from(top_edges[i]);
            let b = u32::from(bot_edges[i]);
            a_edges[i] = ((t * 192 + b * 64 + 128) >> 8) as u8;
            b_edges[i] = ((t * 64 + b * 192 + 128) >> 8) as u8;
        }
        let (a_lo, a_hi) = linear_2x_edge_words(&a_edges);
        let (b_lo, b_hi) = linear_2x_edge_words(&b_edges);
        linear_2x_store_edge_words(dst_a, a_lo, a_hi);
        linear_2x_store_edge_words(dst_b, b_lo, b_hi);
    }
    let interior = src_w.saturating_sub(2);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
        let wx0 = i16x8_sub(i16x8_splat(256), wx1);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let pairs = interior / 2;
        if pairs > 0 {
            let (top_chunks, _) = top.as_chunks::<8>();
            let (bot_chunks, _) = bot.as_chunks::<8>();
            let Some(top_chunks) = top_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(bot_chunks) = bot_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(tail_a) = dst_a.get_mut(8..) else {
                return;
            };
            let Some(tail_b) = dst_b.get_mut(8..) else {
                return;
            };
            let (a_chunks, _) = tail_a.as_chunks_mut::<16>();
            let (b_chunks, _) = tail_b.as_chunks_mut::<16>();
            let Some(a_slice) = a_chunks.get_mut(..pairs) else {
                return;
            };
            let Some(b_slice) = b_chunks.get_mut(..pairs) else {
                return;
            };
            let top_windows = top_chunks.windows(2);
            let bot_windows = bot_chunks.windows(2);
            for (((tp, bp), out_a), out_b) in top_windows
                .zip(bot_windows)
                .zip(a_slice.iter_mut())
                .zip(b_slice.iter_mut())
            {
                let vt = u64x2(u64::from_le_bytes(tp[0]), u64::from_le_bytes(tp[1]));
                let vb = u64x2(u64::from_le_bytes(bp[0]), u64::from_le_bytes(bp[1]));
                let (top0, top1) = linear_2x_h4_row(vt, wx0, wx1, round);
                let (bot0, bot1) = linear_2x_h4_row(vb, wx0, wx1, round);
                let row_a0 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_mul(top0, w192), i16x8_shl(bot0, 6)), round),
                    8,
                );
                let row_a1 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_mul(top1, w192), i16x8_shl(bot1, 6)), round),
                    8,
                );
                linear_2x_store16(out_a, u8x16_narrow_i16x8(row_a0, row_a1));
                let row_b0 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_shl(top0, 6), i16x8_mul(bot0, w192)), round),
                    8,
                );
                let row_b1 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_shl(top1, 6), i16x8_mul(bot1, w192)), round),
                    8,
                );
                linear_2x_store16(out_b, u8x16_narrow_i16x8(row_b0, row_b1));
            }
        }
        if interior & 1 != 0 {
            let mut top_h = [0u8; 16];
            let mut bot_h = [0u8; 16];
            linear_2x_odd_h_pair(top, src_w, &mut top_h);
            linear_2x_odd_h_pair(bot, src_w, &mut bot_h);
            let (top_lo, top_hi) = linear_2x_edge_words(&top_h);
            let (bot_lo, bot_hi) = linear_2x_edge_words(&bot_h);
            let h_top = u64x2(top_lo, top_hi);
            let h_bot = u64x2(bot_lo, bot_hi);
            let w64 = i16x8_splat(64);
            let at = 8 + 16 * pairs;
            if let (Some(slot_a), Some(slot_b)) =
                (dst_a.get_mut(at..at + 8), dst_b.get_mut(at..at + 8))
            {
                slot_a.copy_from_slice(
                    &linear_2x_v_u64(h_top, h_bot, w192, w64, round).to_le_bytes(),
                );
                slot_b.copy_from_slice(
                    &linear_2x_v_u64(h_top, h_bot, w64, w192, round).to_le_bytes(),
                );
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if interior > 0 {
            let mut top_prev = linear_2x_row_texel(top, 0);
            let mut top_cur = linear_2x_row_texel(top, 1);
            let mut bot_prev = linear_2x_row_texel(bot, 0);
            let mut bot_cur = linear_2x_row_texel(bot, 1);
            let (interior_a, _) = dst_a[8..].as_chunks_mut::<8>();
            let (interior_b, _) = dst_b[8..].as_chunks_mut::<8>();
            for (i, (out_a, out_b)) in interior_a
                .iter_mut()
                .zip(interior_b.iter_mut())
                .take(interior)
                .enumerate()
            {
                let top_next = linear_2x_row_texel(top, i + 2);
                let bot_next = linear_2x_row_texel(bot, i + 2);
                let h_top_even = linear_2x_h_pixel(top_prev, top_cur, 192);
                let h_top_odd = linear_2x_h_pixel(top_cur, top_next, 64);
                let h_bot_even = linear_2x_h_pixel(bot_prev, bot_cur, 192);
                let h_bot_odd = linear_2x_h_pixel(bot_cur, bot_next, 64);
                let a_even = linear_2x_v_pixel(h_top_even, h_bot_even, 64);
                let a_odd = linear_2x_v_pixel(h_top_odd, h_bot_odd, 64);
                let b_even = linear_2x_v_pixel(h_top_even, h_bot_even, 192);
                let b_odd = linear_2x_v_pixel(h_top_odd, h_bot_odd, 192);
                *out_a = [
                    a_even[0], a_even[1], a_even[2], a_even[3], a_odd[0], a_odd[1], a_odd[2],
                    a_odd[3],
                ];
                *out_b = [
                    b_even[0], b_even[1], b_even[2], b_even[3], b_odd[0], b_odd[1], b_odd[2],
                    b_odd[3],
                ];
                top_prev = top_cur;
                top_cur = top_next;
                bot_prev = bot_cur;
                bot_cur = bot_next;
            }
        }
    }
}

/// Runs the full-plane exact 2x bilinear RGBA8 path when the blit matches it exactly.
#[inline(never)]
fn blit_linear_2x_if_exact(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let exact_2x = src_w > 0
        && src_h > 0
        && dst_w == src_w * 2
        && dst_h == src_h * 2
        && src_gl_rect == [0, 0, src_w, src_h]
        && dst_gl_rect == [0, 0, dst_w, dst_h]
        && region
            == Rect {
                x: 0,
                y: 0,
                w: dst_w,
                h: dst_h,
            };
    if !exact_2x {
        return false;
    }
    let src_len = src_w as usize * src_h as usize * 4;
    let dst_len = dst_w as usize * dst_h as usize * 4;
    if src.len() != src_len || dst.len() != dst_len {
        return false;
    }
    blit_linear_2x_plane(src, dst, src_w as usize, src_h as usize);
    true
}

/// Full-plane exact 2x bilinear RGBA8 upscale with constant 64/192 weights.
#[inline(never)]
fn blit_linear_2x_plane(src: &[u8], dst: &mut [u8], src_w: usize, src_h: usize) {
    if src_w == 0 || src_h == 0 {
        return;
    }
    let src_row_bytes = src_w * 4;
    let dst_row_bytes = src_w * 8;
    let middle_bytes = dst_row_bytes * 2 * (src_h - 1);
    let Some((first_src, rest_src)) = src.split_at_checked(src_row_bytes) else {
        return;
    };
    let Some((first_dst, rest_dst)) = dst.split_at_mut_checked(dst_row_bytes) else {
        return;
    };
    let Some((middle_dst, last_dst)) = rest_dst.split_at_mut_checked(middle_bytes) else {
        return;
    };
    linear_2x_row_single(first_src, first_dst, src_w);
    let mut prev_src = first_src;
    let mut src_rest = rest_src;
    let mut dst_rest = middle_dst;
    let pair_bytes = dst_row_bytes * 2;
    for _ in 1..src_h {
        let Some((next_src, src_tail)) = src_rest.split_at_checked(src_row_bytes) else {
            return;
        };
        let Some((pair, dst_tail)) = dst_rest.split_at_mut_checked(pair_bytes) else {
            return;
        };
        let Some((row_a, row_b)) = pair.split_at_mut_checked(dst_row_bytes) else {
            return;
        };
        linear_2x_row_pair(prev_src, next_src, row_a, row_b, src_w);
        prev_src = next_src;
        src_rest = src_tail;
        dst_rest = dst_tail;
    }
    linear_2x_row_single(prev_src, last_dst, src_w);
}

/// Bilinear RGBA8 blit for non-sRGB planes, fixed-point and two pixels per SIMD step.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba8_linear(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let x_taps = blit_linear_x_taps(region.x, region.w, src_w, sx, dx, sw, dw);
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    let src_w_i = i64::from(src_w);
    let row_bytes = region.w as usize * 4;
    let (tap_pairs, tail_tap) = x_taps.as_chunks::<2>();
    for py in region.y..region.y + region.h {
        let gl_y = dst_h as f32 - py as f32 - 0.5;
        let cy = src_h as f32 - (sy + ((gl_y - dy) / dh) * sh) - 0.5;
        let y0f = cy.floor();
        let fy = (cy - y0f).clamp(0.0, 1.0);
        let wy1 = (fy * 256.0 + 0.5) as u16;
        let y0 = y0f as i64;
        let row0 = rgba8_row(src, src_w, src_h, y0, src_stride);
        let row1 = rgba8_row(src, src_w, src_h, y0.saturating_add(1), src_stride);
        let dst_start = py as usize * dst_stride + region.x as usize * 4;
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            continue;
        };
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let rows = row0.zip(row1);
        let (dst_pairs, tail) = dst_row.as_chunks_mut::<8>();
        for (out, pair) in dst_pairs.iter_mut().zip(tap_pairs.iter()) {
            let [ta, tb] = *pair;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            if ta.interior & tb.interior {
                if let Some((r0, r1)) = rows {
                    let (off_a, off_b) = (ta.x0 as usize * 4, tb.x0 as usize * 4);
                    if let (Some(a0), Some(b0), Some(a1), Some(b1)) = (
                        rgba8_pair_word(r0, off_a),
                        rgba8_pair_word(r0, off_b),
                        rgba8_pair_word(r1, off_a),
                        rgba8_pair_word(r1, off_b),
                    ) {
                        let word = blend_pair_rgba8(a0, b0, a1, b1, ta.wx1, tb.wx1, wy1);
                        *out = word.to_le_bytes();
                        continue;
                    }
                }
            }
            let pa = blit_linear_pixel(row0, row1, ta, wy1, src_w_i);
            let pb = blit_linear_pixel(row0, row1, tb, wy1, src_w_i);
            *out = [pa[0], pa[1], pa[2], pa[3], pb[0], pb[1], pb[2], pb[3]];
        }
        let (tail_slots, _) = tail.as_chunks_mut::<4>();
        if let (Some(tap), Some(slot)) = (tail_tap.first(), tail_slots.first_mut()) {
            *slot = blit_linear_pixel(row0, row1, *tap, wy1, src_w_i);
        }
    }
}

/// Nearest RGBA8 blit for non-sRGB planes, precomputing each column's source byte offset.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba8_nearest(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let x_taps = blit_nearest_x_taps(region.x, region.w, src_w, sx, dx, sw, dw);
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    let row_bytes = region.w as usize * 4;
    let (tap_pairs, tail_tap) = x_taps.as_chunks::<2>();
    for py in region.y..region.y + region.h {
        let gl_y = dst_h as f32 - py as f32 - 0.5;
        let ty = (src_h as f32 - (sy + ((gl_y - dy) / dh) * sh)).floor() as i64;
        let row = rgba8_row(src, src_w, src_h, ty, src_stride);
        let dst_start = py as usize * dst_stride + region.x as usize * 4;
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            continue;
        };
        let Some(row) = row else {
            dst_row.fill(0);
            continue;
        };
        let (dst_pairs, tail) = dst_row.as_chunks_mut::<8>();
        for (out, pair) in dst_pairs.iter_mut().zip(tap_pairs.iter()) {
            let [ta, tb] = *pair;
            let a = if ta.valid {
                rgba8_pixel_at(row, ta.off)
            } else {
                [0; 4]
            };
            let b = if tb.valid {
                rgba8_pixel_at(row, tb.off)
            } else {
                [0; 4]
            };
            *out = [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]];
        }
        let (tail_slots, _) = tail.as_chunks_mut::<4>();
        if let (Some(tap), Some(slot)) = (tail_tap.first(), tail_slots.first_mut()) {
            *slot = if tap.valid {
                rgba8_pixel_at(row, tap.off)
            } else {
                [0; 4]
            };
        }
    }
}

/// Clamped top-down destination region of a plane blit; `None` when nothing is copied.
fn blit_region(width: u32, height: u32, dst_gl_rect: [i32; 4], scissor: Rect) -> Option<Rect> {
    if dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0 {
        return None;
    }
    let region = dst_topdown_region(width, height, dst_gl_rect).intersect(scissor);
    if region.is_empty() {
        None
    } else {
        Some(region)
    }
}

/// Nearest-sampled copy of one scalar plane, sharing the color blit's coordinate mapping.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scalar_plane<T: Copy>(
    src: &[T],
    src_dims: (u32, u32),
    dst: &mut [T],
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) {
    let (sw, sh) = (src_gl_rect[2], src_gl_rect[3]);
    let (dw, dh) = (dst_gl_rect[2], dst_gl_rect[3]);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src_dims.0 == 0 || src_dims.1 == 0 {
        return;
    }
    let sx = src_gl_rect[0] as f32;
    let sy = src_gl_rect[1] as f32;
    let dx = dst_gl_rect[0] as f32;
    let dy = dst_gl_rect[1] as f32;
    let (sw_f, sh_f) = (sw as f32, sh as f32);
    let (dw_f, dh_f) = (dw as f32, dh as f32);
    let max_x = src_dims.0 as f32 - 1.0;
    let max_y = src_dims.1 as f32 - 1.0;
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_dims.1 as f32 - py as f32 - 0.5;
        let src_td_y = src_dims.1 as f32 - (sy + (gl_y - dy) / dh_f * sh_f);
        let fy = src_td_y.floor();
        if !fy.is_finite() {
            continue;
        }
        let ty = if fy < 0.0 {
            0.0
        } else if fy > max_y {
            max_y
        } else {
            fy
        } as usize;
        let row_base = ty * src_stride;
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let src_td_x = sx + (gl_x - dx) / dw_f * sw_f;
            let fx = src_td_x.floor();
            if !fx.is_finite() {
                continue;
            }
            let tx = if fx < 0.0 {
                0.0
            } else if fx > max_x {
                max_x
            } else {
                fx
            } as usize;
            let dst_at = py as usize * dst_stride + px as usize;
            let (Some(&texel), Some(slot)) = (src.get(row_base + tx), dst.get_mut(dst_at)) else {
                continue;
            };
            *slot = texel;
        }
    }
}

/// Channel count and integer class of a `glReadPixels` format enum.
fn read_format(format: u32) -> Option<(usize, bool)> {
    Some(match format {
        GL_RED => (1, false),
        GL_RG => (2, false),
        GL_RGB => (3, false),
        GL_RGBA => (4, false),
        GL_RED_INTEGER => (1, true),
        GL_RG_INTEGER => (2, true),
        GL_RGB_INTEGER => (3, true),
        GL_RGBA_INTEGER => (4, true),
        _ => return None,
    })
}

/// One `glReadPixels` destination type: component width and conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadKind {
    UnitByte,
    Float,
    HalfFloat,
    Uint,
    Int,
}

impl ReadKind {
    fn from_gl(ty: u32) -> Option<Self> {
        Some(match ty {
            GL_UNSIGNED_BYTE => Self::UnitByte,
            GL_FLOAT => Self::Float,
            GL_HALF_FLOAT | GL_HALF_FLOAT_OES => Self::HalfFloat,
            GL_UNSIGNED_INT => Self::Uint,
            GL_INT => Self::Int,
            _ => return None,
        })
    }

    fn component_bytes(self) -> usize {
        match self {
            Self::UnitByte => 1,
            Self::HalfFloat => 2,
            Self::Float | Self::Uint | Self::Int => 4,
        }
    }

    fn is_integer(self) -> bool {
        matches!(self, Self::Uint | Self::Int)
    }
}

/// `a * b` without wasm32's emulated 64-bit overflow multiply when both fit in `u32`.
#[inline(always)]
fn checked_mul_u64(a: u64, b: u64) -> Option<u64> {
    if a <= u64::from(u32::MAX) && b <= u64::from(u32::MAX) {
        Some(a * b)
    } else {
        checked_mul_u64_large(a, b)
    }
}

/// Slow `checked_mul_u64` branch for operands wider than `u32`.
#[inline(never)]
fn checked_mul_u64_large(a: u64, b: u64) -> Option<u64> {
    if a == 0 || b <= u64::MAX / a {
        Some(a * b)
    } else {
        None
    }
}

/// Rounds `value` up to a multiple of `align` (`align >= 1`).
#[inline(always)]
fn align_up_u64(value: u64, align: u64) -> u64 {
    if align.is_power_of_two() {
        (value + align - 1) & !(align - 1)
    } else {
        (value + align - 1) / align * align
    }
}

/// Builds a tightly packed in-bounds RGBA8 readback without pre-zeroing, or `None` if not tight.
#[allow(clippy::too_many_arguments)]
fn read_rgba8_tight(
    src: &[u8],
    plane_w: i64,
    plane_h: i64,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pack_skip_pixels: u32,
    pack_skip_rows: u32,
    stride: usize,
    total: usize,
) -> Option<Vec<u8>> {
    let row_bytes = w as usize * 4;
    if row_bytes == 0
        || h == 0
        || pack_skip_pixels != 0
        || pack_skip_rows != 0
        || x < 0
        || y < 0
        || i64::from(x) + i64::from(w) > plane_w
        || i64::from(y) + i64::from(h) > plane_h
        || stride != row_bytes
        || total != row_bytes.checked_mul(h as usize)?
    {
        return None;
    }
    let src_stride = plane_w as usize * 4;
    let mut out = Vec::with_capacity(total);
    if h == 1 {
        let ty = plane_h - 1 - i64::from(y);
        let start = ty as usize * src_stride + x as usize * 4;
        out.extend_from_slice(src.get(start..start + row_bytes)?);
        return Some(out);
    }
    for row in 0..h as usize {
        let ty = plane_h - 1 - (i64::from(y) + row as i64);
        let start = ty as usize * src_stride + x as usize * 4;
        let src_row = src.get(start..start + row_bytes)?;
        out.extend_from_slice(src_row);
    }
    if out.len() == total {
        Some(out)
    } else {
        None
    }
}

/// Row-copies an RGBA/UNSIGNED_BYTE readback from a full RGBA8 plane into a validated layout.
#[allow(clippy::too_many_arguments)]
fn copy_rgba8_read_rows(
    src: &[u8],
    out: &mut [u8],
    plane_w: i64,
    plane_h: i64,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pack_skip_pixels: usize,
    pack_skip_rows: usize,
    stride: usize,
) {
    let x0 = i64::from(x).max(0);
    let x1 = (i64::from(x) + i64::from(w)).min(plane_w);
    let copy_w = (x1 - x0).max(0) as usize;
    if copy_w == 0 || plane_w <= 0 || plane_h <= 0 {
        return;
    }
    // Valid GL rows are those whose top-down row lands in `0..plane_h`.
    let row_start = (-i64::from(y)).max(0);
    let row_end = (plane_h - i64::from(y)).min(i64::from(h));
    if row_start >= row_end {
        return;
    }
    let row_start = row_start as usize;
    let rows = row_end as usize - row_start;
    let dst_x = (x0 - i64::from(x)) as usize;
    let copy_bytes = copy_w * 4;
    let src_stride = plane_w as usize * 4;
    let ty_idx = (plane_h - 1 - (i64::from(y) + row_start as i64)) as usize;
    let mut src_start = ty_idx * src_stride + x0 as usize * 4;
    let mut dst_start = (pack_skip_rows + row_start) * stride + (pack_skip_pixels + dst_x) * 4;
    for _ in 0..rows {
        if let (Some(src_row), Some(dst_row)) = (
            src.get(src_start..src_start + copy_bytes),
            out.get_mut(dst_start..dst_start + copy_bytes),
        ) {
            dst_row.copy_from_slice(src_row);
        }
        // Top-down rows run opposite to GL rows, so the source row walks backwards.
        src_start = src_start.wrapping_sub(src_stride);
        dst_start += stride;
    }
}

/// Writes one texel of `channels` components into `slot` in the requested read type.
fn write_texel(
    kind: ReadKind,
    plane: &ColorPlane,
    float_plane: bool,
    idx: usize,
    channels: usize,
    slot: &mut [u8],
) {
    let comp = kind.component_bytes();
    // GLES 3.0 §4.3.2: an sRGB plane returns its stored bytes for integer and
    // normalized-fixed destinations, and only decodes to linear for float reads.
    if let ColorPlane::Rgba8(px) = plane {
        if px.srgb {
            let base = idx * 4;
            for ch in 0..channels.min(4) {
                let Some(&stored) = px.bytes.get(base + ch) else {
                    continue;
                };
                let linear = if ch == 3 {
                    f32::from(stored) / 255.0
                } else {
                    srgb_decode(stored)
                };
                let bytes = encode_component(kind, linear, Some(stored), false);
                let at = ch * comp;
                if let Some(dst) = slot.get_mut(at..at + comp) {
                    let src = bytes.get(..comp).unwrap_or(&[]);
                    for (dst_byte, value) in dst.iter_mut().zip(src) {
                        *dst_byte = *value;
                    }
                }
            }
            return;
        }
    }
    let rgba = plane.read_rgba(idx);
    for (ch, &v) in rgba.iter().enumerate().take(channels) {
        let bytes = encode_component(kind, v, None, float_plane);
        let at = ch * comp;
        if let Some(dst) = slot.get_mut(at..at + comp) {
            let src = bytes.get(..comp).unwrap_or(&[]);
            for (dst_byte, value) in dst.iter_mut().zip(src) {
                *dst_byte = *value;
            }
        }
    }
}

/// Encodes one read component; `stored` is the raw byte of an sRGB plane component.
fn encode_component(kind: ReadKind, value: f32, stored: Option<u8>, float_plane: bool) -> [u8; 4] {
    match kind {
        ReadKind::UnitByte => [stored.unwrap_or_else(|| to_u8(value)), 0, 0, 0],
        ReadKind::Float => value.to_le_bytes(),
        ReadKind::HalfFloat => {
            let half = f32_to_f16(value).to_le_bytes();
            [half[0], half[1], 0, 0]
        }
        ReadKind::Uint => {
            let int = stored.map_or_else(|| stored_int(value, float_plane), i64::from);
            (int.clamp(0, i64::from(u32::MAX)) as u32).to_le_bytes()
        }
        ReadKind::Int => {
            let int = stored.map_or_else(|| stored_int(value, float_plane), i64::from);
            (int.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32).to_le_bytes()
        }
    }
}

/// Integer value of a stored component: the raw byte for 8-bit planes, truncated for floats.
#[inline(always)]
fn stored_int(v: f32, float_plane: bool) -> i64 {
    if float_plane {
        v as i64
    } else {
        (v * 255.0).round() as i64
    }
}

/// Encodes an `f32` as an IEEE-754 binary16 bit pattern, rounding to nearest even.
fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let unbiased = exp - 127 + 15;
    if unbiased >= 0x1F {
        return sign | 0x7C00;
    }
    if unbiased <= 0 {
        // Subnormal or zero: reinstate the implicit bit and round the shifted mantissa.
        if unbiased < -10 {
            return sign;
        }
        let mant = mant | 0x0080_0000;
        let shift = (14 - unbiased) as u32;
        let half = (mant >> shift) as u16;
        let rem = mant & ((1 << shift) - 1);
        let round = rem > (1 << (shift - 1)) || (rem == (1 << (shift - 1)) && half & 1 == 1);
        return sign | half.wrapping_add(u16::from(round));
    }
    let half = ((unbiased as u32) << 10) as u16 | (mant >> 13) as u16;
    let rem = mant & 0x1FFF;
    let round = rem > 0x1000 || (rem == 0x1000 && half & 1 == 1);
    sign | half.wrapping_add(u16::from(round))
}

/// True when `rect` covers the whole `width` x `height` plane.
fn is_full_rect(width: u32, height: u32, rect: Rect) -> bool {
    rect.x == 0 && rect.y == 0 && rect.w == width as i32 && rect.h == height as i32
}

/// True when `rect` is non-empty and lies fully inside the `width` x `height` plane.
fn rect_fits_plane(width: u32, height: u32, rect: Rect) -> bool {
    let x0 = i64::from(rect.x);
    let y0 = i64::from(rect.y);
    !rect.is_empty()
        && x0 >= 0
        && y0 >= 0
        && x0 + i64::from(rect.w) <= i64::from(width)
        && y0 + i64::from(rect.h) <= i64::from(height)
}

/// True when a bottom-left GL rect is non-empty and lies fully inside the plane.
fn rect_in_bounds(width: u32, height: u32, gl_rect: [i32; 4]) -> bool {
    let x = i64::from(gl_rect[0]);
    let y = i64::from(gl_rect[1]);
    let w = i64::from(gl_rect[2]);
    let h = i64::from(gl_rect[3]);
    w > 0 && h > 0 && x >= 0 && y >= 0 && x + w <= i64::from(width) && y + h <= i64::from(height)
}

/// Contiguous element range of one top-down plane row inside `rect`.
fn row_span(width: u32, rect: Rect, y: i32, channels: usize) -> (usize, usize) {
    let start = (y as usize * width as usize + rect.x as usize) * channels;
    (start, start + rect.w as usize * channels)
}

/// Sets the alpha byte of every RGBA8 pixel to 255, four pixels per vector step.
fn fill_alpha_255(bytes: &mut [u8]) {
    let (chunks, tail) = bytes.as_chunks_mut::<16>();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let opaque = i32x4_splat(0xFF00_0000_u32 as i32);
        for chunk in chunks {
            // Two `u64` halves are one `v128`; the safe round trip keeps the load/store at the
            // slice's 1-byte alignment instead of asserting a 16-byte-aligned pointer.
            let (halves, _) = chunk.as_chunks_mut::<8>();
            let pixels = u64x2(u64::from_le_bytes(halves[0]), u64::from_le_bytes(halves[1]));
            let out = v128_or(pixels, opaque);
            halves[0] = u64x2_extract_lane::<0>(out).to_le_bytes();
            halves[1] = u64x2_extract_lane::<1>(out).to_le_bytes();
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    for chunk in chunks {
        // Four LE `u32` pixels per step: OR-ing the high byte sets each alpha to 255.
        for px in chunk.as_chunks_mut::<4>().0 {
            *px = (u32::from_le_bytes(*px) | 0xFF00_0000).to_le_bytes();
        }
    }
    for px in tail.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
}

/// Minimum span where repeating a pattern by doubling with bulk copies beats stores.
const PATTERN_COPY_MIN_BYTES: usize = 64 * 1024;

/// Fills a small float span, using bulk zero stores for an exact +0.0 clear.
#[inline(always)]
fn fill_f32_span_small(span: &mut [f32], value: f32) {
    if value.to_bits() == 0 {
        span.fill(0.0);
    } else {
        span.fill(value);
    }
}

/// Repeats one float over a large span by doubling a bulk copy.
#[inline(never)]
fn fill_f32_bulk(span: &mut [f32], value: f32) {
    let splat = [value; 4];
    if let Some(first) = span.get_mut(..4) {
        first.copy_from_slice(&splat);
    }
    let mut filled = 4usize;
    while filled < span.len() {
        let n = filled.min(span.len() - filled);
        span.copy_within(0..n, filled);
        filled += n;
    }
}

/// Fills a float span, using bulk copies above the pattern threshold.
#[inline(always)]
fn fill_f32_span(span: &mut [f32], value: f32) {
    if value.to_bits() == 0 {
        span.fill(0.0);
    } else if span.len() >= PATTERN_COPY_MIN_BYTES / 4 {
        fill_f32_bulk(span, value);
    } else {
        span.fill(value);
    }
}

/// Fills the scissored `rect` of an f32 plane.
#[inline(never)]
fn fill_plane_f32(buf: &mut [f32], width: u32, height: u32, rect: Rect, value: f32) {
    let full = is_full_rect(width, height, rect);
    let band = rect.x == 0 && rect.w == width as i32;
    if full || band {
        let (start, end) = if full {
            (0, width as usize * height as usize)
        } else {
            let start = rect.y as usize * width as usize;
            (start, start + rect.h as usize * width as usize)
        };
        if let Some(span) = buf.get_mut(start..end) {
            fill_f32_span(span, value);
        }
        return;
    }
    for py in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, py, 1);
        if let Some(row) = buf.get_mut(start..end) {
            fill_f32_span_small(row, value);
        }
    }
}

/// Fills `rect` of a one-element-per-pixel plane, one `fill` per row otherwise.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fill_plane<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    value: T,
) {
    let rect = Rect { x, y, w, h };
    if is_full_rect(width, height, rect) {
        buf.fill(value);
        return;
    }
    for py in y..y + h {
        let (start, end) = row_span(width, rect, py, 1);
        if let Some(row) = buf.get_mut(start..end) {
            row.fill(value);
        }
    }
}

/// Applies a masked stencil clear to the scissored rect of a stencil plane.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn clear_stencil_masked(
    buf: &mut [u8],
    width: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    val: u8,
    write_mask: u8,
) {
    let masked_val = val & write_mask;
    let keep_mask = !write_mask;
    let rect = Rect { x, y, w, h };
    for py in y..y + h {
        let (start, end) = row_span(width, rect, py, 1);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for s in row {
            *s = (*s & keep_mask) | masked_val;
        }
    }
}

/// True when bit `index` of a tile-clean bitset is set.
fn clean_bit(bits: &[u64], index: usize) -> bool {
    bits.get(index / 64)
        .is_some_and(|word| (word >> (index % 64)) & 1 != 0)
}

/// Fills one 32x32 grid tile of a scalar plane, clamped to the plane's edge.
fn fill_clean_tile<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tx: usize,
    ty: usize,
    value: T,
) {
    let x0 = tx * TILE_CLEAN_SIZE;
    let y0 = ty * TILE_CLEAN_SIZE;
    let x1 = (x0 + TILE_CLEAN_SIZE).min(width as usize);
    let y1 = (y0 + TILE_CLEAN_SIZE).min(height as usize);
    if x0 >= x1 {
        return;
    }
    for y in y0..y1 {
        let start = y * width as usize + x0;
        if let Some(row) = buf.get_mut(start..start + (x1 - x0)) {
            row.fill(value);
        }
    }
}

/// Fills every clean grid tile of a scalar plane with the deferred clear value.
fn fill_clean_tiles<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tiles_x: usize,
    tiles_y: usize,
    clean: &[u64],
    value: T,
) {
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            if clean_bit(clean, ty * tiles_x + tx) {
                fill_clean_tile(buf, width, height, tx, ty, value);
            }
        }
    }
}

/// Fills the clean grid tiles of a scalar plane that a pixel rect touches.
#[allow(clippy::too_many_arguments)]
fn fill_clean_tiles_in_rect<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tiles_x: usize,
    tiles_y: usize,
    clean: &[u64],
    rect: Rect,
    value: T,
) {
    if tiles_x == 0 || tiles_y == 0 || rect.is_empty() {
        return;
    }
    let tx0 = (rect.x.max(0) as usize) / TILE_CLEAN_SIZE;
    let ty0 = (rect.y.max(0) as usize) / TILE_CLEAN_SIZE;
    let tx1 = (((rect.x + rect.w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
    let ty1 = (((rect.y + rect.h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
    for ty in ty0..=ty1.min(tiles_y - 1) {
        for tx in tx0..=tx1.min(tiles_x - 1) {
            if clean_bit(clean, ty * tiles_x + tx) {
                fill_clean_tile(buf, width, height, tx, ty, value);
            }
        }
    }
}

/// Fills the scissored `rect` of an RGBA8 plane with an unmasked pre-packed pixel.
#[inline(never)]
fn fill_rgba8_rect(buf: &mut [u8], width: u32, height: u32, rect: Rect, packed: [u8; 4]) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    let uniform = packed[0] == packed[1] && packed[1] == packed[2] && packed[2] == packed[3];
    let full = is_full_rect(width, height, rect);
    let band = rect.x == 0 && rect.w == width as i32;
    if full || band {
        let (start, end) = if full {
            (0, width as usize * height as usize * 4)
        } else {
            let start = rect.y as usize * width as usize * 4;
            (start, start + rect.h as usize * width as usize * 4)
        };
        if let Some(span) = buf.get_mut(start..end) {
            fill_rgba8_span(span, packed, uniform);
        }
        return;
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        if let Some(row) = buf.get_mut(start..end) {
            fill_rgba8_row_span(row, packed, uniform);
        }
    }
}

/// Fills a contiguous RGBA8 span, using bulk copies above the pattern threshold.
#[inline(always)]
fn fill_rgba8_span(buf: &mut [u8], packed: [u8; 4], uniform: bool) {
    if uniform {
        buf.fill(packed[0]);
    } else {
        fill_rgba8_pattern(buf, packed);
    }
}

/// Fills one RGBA8 row, whose byte length stays below the bulk pattern threshold.
#[inline(always)]
fn fill_rgba8_row_span(buf: &mut [u8], packed: [u8; 4], uniform: bool) {
    if uniform {
        buf.fill(packed[0]);
    } else {
        fill_rgba8_pattern_small(buf, packed);
    }
}

/// Fills an RGBA8 byte span with a repeating non-uniform pixel pattern.
#[inline(always)]
fn fill_rgba8_pattern(buf: &mut [u8], packed: [u8; 4]) {
    if buf.len() >= PATTERN_COPY_MIN_BYTES {
        fill_rgba8_bulk(buf, packed);
    } else {
        fill_rgba8_pattern_small(buf, packed);
    }
}

/// Repeats one RGBA8 pixel over a large span by doubling a bulk copy.
#[inline(always)]
fn fill_rgba8_bulk(buf: &mut [u8], packed: [u8; 4]) {
    let [r, g, b, a] = packed;
    let pat = [r, g, b, a, r, g, b, a, r, g, b, a, r, g, b, a];
    let (head, _) = buf.as_chunks_mut::<16>();
    head[0] = pat;
    let mut filled = 16usize;
    while filled < buf.len() {
        let n = filled.min(buf.len() - filled);
        buf.copy_within(0..n, filled);
        filled += n;
    }
}

/// Fills a small RGBA8 span with a repeating non-uniform pixel pattern.
#[inline(always)]
fn fill_rgba8_pattern_small(buf: &mut [u8], packed: [u8; 4]) {
    let [r, g, b, a] = packed;
    let pat = [r, g, b, a, r, g, b, a, r, g, b, a, r, g, b, a];
    let (chunks, tail) = buf.as_chunks_mut::<16>();
    chunks.fill(pat);
    let (pixels, bytes) = tail.as_chunks_mut::<4>();
    for px in pixels {
        *px = packed;
    }
    for (slot, value) in bytes.iter_mut().zip(packed) {
        *slot = value;
    }
}

/// Fills the scissored `rect` of an RGBA8 plane, honoring a partial channel mask.
#[cold]
#[inline(never)]
fn clear_color_rgba8_masked(
    buf: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    packed: [u8; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for px in row.chunks_exact_mut(4) {
            for ((slot, value), enabled) in px.iter_mut().zip(packed).zip(mask) {
                if enabled {
                    *slot = value;
                }
            }
        }
    }
}

/// Clears the scissored `rect` of an sRGB RGBA8 plane, encoding linear RGB first.
#[cold]
#[inline(never)]
fn clear_color_rgba8_srgb(
    buf: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    let packed = srgb_pack(rgba);
    if mask == [true; 4] {
        fill_rgba8_rect(buf, width, height, rect, packed);
    } else {
        clear_color_rgba8_masked(buf, width, height, rect, packed, mask);
    }
}

/// Fills the scissored `rect` of an RGBA32F plane, honoring the per-channel mask.
#[inline(never)]
fn clear_color_rgba32f(
    buf: &mut [f32],
    width: u32,
    height: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    if mask == [true; 4] {
        if is_full_rect(width, height, rect) {
            fill_rgba32f_span(buf, rgba);
            return;
        }
        for y in rect.y..rect.y + rect.h {
            let (start, end) = row_span(width, rect, y, 4);
            let Some(row) = buf.get_mut(start..end) else {
                continue;
            };
            fill_rgba32f_span(row, rgba);
        }
        return;
    }
    clear_color_rgba32f_masked(buf, width, rect, rgba, mask);
}

/// Outlined masked RGBA32F clear; cold so the unmasked fill stays small.
#[cold]
#[inline(never)]
fn clear_color_rgba32f_masked(
    buf: &mut [f32],
    width: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    let mut mask_bits = 0u8;
    for (bit, enabled) in mask.iter().enumerate() {
        if *enabled {
            mask_bits |= 1 << bit;
        }
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for px in row.as_chunks_mut::<4>().0 {
            let mut bits = mask_bits;
            while bits != 0 {
                let ch = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let (Some(slot), Some(&value)) = (px.get_mut(ch), rgba.get(ch)) {
                    *slot = value;
                }
            }
        }
    }
}

/// Fills one RGBA32F span, using bulk zero stores for an exact +0.0 clear.
#[inline(always)]
fn fill_rgba32f_span(span: &mut [f32], rgba: [f32; 4]) {
    if rgba.iter().all(|channel| channel.to_bits() == 0) {
        span.fill(0.0);
        return;
    }
    fill_rgba32f_pattern(span, rgba);
}

/// Fills one RGBA32F span with a pre-splatted pixel, one vector store per pixel.
#[inline(always)]
fn fill_rgba32f_pattern(span: &mut [f32], rgba: [f32; 4]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v = i32x4(
            rgba[0].to_bits() as i32,
            rgba[1].to_bits() as i32,
            rgba[2].to_bits() as i32,
            rgba[3].to_bits() as i32,
        );
        let lo = u64x2_extract_lane::<0>(v);
        let hi = u64x2_extract_lane::<1>(v);
        let splat = [
            f32::from_bits(lo as u32),
            f32::from_bits((lo >> 32) as u32),
            f32::from_bits(hi as u32),
            f32::from_bits((hi >> 32) as u32),
        ];
        span.as_chunks_mut::<4>().0.fill(splat);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        span.as_chunks_mut::<4>().0.fill(rgba);
    }
}

#[inline(always)]
fn sample_texel(plane: &ColorPlane, width: u32, height: u32, x: i64, y: i64) -> [f32; 4] {
    if !(0..width as i64).contains(&x) || !(0..height as i64).contains(&y) {
        return [0.0; 4];
    }
    plane.read_rgba(y as usize * width as usize + x as usize)
}

#[inline(always)]
fn sample_nearest(plane: &ColorPlane, width: u32, height: u32, x: f32, y: f32) -> [f32; 4] {
    sample_texel(plane, width, height, x.floor() as i64, y.floor() as i64)
}

#[inline(always)]
fn sample_bilinear(plane: &ColorPlane, width: u32, height: u32, x: f32, y: f32) -> [f32; 4] {
    let cx = x - 0.5;
    let cy = y - 0.5;
    let x0f = cx.floor();
    let y0f = cy.floor();
    let fx = cx - x0f;
    let fy = cy - y0f;
    let x0 = x0f as i64;
    let y0 = y0f as i64;
    let c00 = sample_texel(plane, width, height, x0, y0);
    let c10 = sample_texel(plane, width, height, x0 + 1, y0);
    let c01 = sample_texel(plane, width, height, x0, y0 + 1);
    let c11 = sample_texel(plane, width, height, x0 + 1, y0 + 1);
    let top = [
        c00[0] + (c10[0] - c00[0]) * fx,
        c00[1] + (c10[1] - c00[1]) * fx,
        c00[2] + (c10[2] - c00[2]) * fx,
        c00[3] + (c10[3] - c00[3]) * fx,
    ];
    let bottom = [
        c01[0] + (c11[0] - c01[0]) * fx,
        c01[1] + (c11[1] - c01[1]) * fx,
        c01[2] + (c11[2] - c01[2]) * fx,
        c01[3] + (c11[3] - c01[3]) * fx,
    ];
    [
        top[0] + (bottom[0] - top[0]) * fy,
        top[1] + (bottom[1] - top[1]) * fy,
        top[2] + (bottom[2] - top[2]) * fy,
        top[3] + (bottom[3] - top[3]) * fy,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_close(actual: [f32; 4], expected: [f32; 4]) {
        for i in 0..4 {
            assert!(
                (actual[i] - expected[i]).abs() < 1e-6,
                "lane {i}: {} vs {}",
                actual[i],
                expected[i]
            );
        }
    }

    /// Exact (bitwise) comparison, including signed zero and NaN payloads.
    fn assert_bits(actual: [f32; 4], expected: [f32; 4]) {
        for i in 0..4 {
            assert_eq!(
                actual[i].to_bits(),
                expected[i].to_bits(),
                "lane {i}: {:?} vs {:?}",
                actual[i],
                expected[i]
            );
        }
    }

    /// Test-only copy of the general blend path, used to prove the fast paths are exact.
    fn general_blend(src: [f32; 4], dst: [f32; 4], state: &BlendState) -> [f32; 4] {
        if !state.enabled {
            return src;
        }
        let sf = blend_factor(state.src_rgb, src, dst, state.constant_color);
        let df = blend_factor(state.dst_rgb, src, dst, state.constant_color);
        let saf = blend_factor(state.src_alpha, src, dst, state.constant_color);
        let daf = blend_factor(state.dst_alpha, src, dst, state.constant_color);
        let rgb_minmax = matches!(state.eq_rgb, BlendEquation::Min | BlendEquation::Max);
        let rgb: [f32; 3] = core::array::from_fn(|i| {
            let (s, d) = if rgb_minmax {
                (src[i], dst[i])
            } else {
                (src[i] * sf[i], dst[i] * df[i])
            };
            blend_equation(state.eq_rgb, s, d)
        });
        let alpha_minmax = matches!(state.eq_alpha, BlendEquation::Min | BlendEquation::Max);
        let (s, d) = if alpha_minmax {
            (src[3], dst[3])
        } else {
            (src[3] * saf[3], dst[3] * daf[3])
        };
        [rgb[0], rgb[1], rgb[2], blend_equation(state.eq_alpha, s, d)]
    }

    fn fill(plane: &mut ColorPlane, colors: &[[f32; 4]]) {
        for (idx, color) in colors.iter().enumerate() {
            plane.write_rgba(idx, *color, [true; 4]);
        }
    }

    /// Test-only copy of the per-pixel blit loop the 1:1 row copy replaces.
    fn blit_reference(
        dst: &mut RenderTarget,
        src: &RenderTarget,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        linear: bool,
        gl_scissor: Option<Rect>,
    ) {
        let scissor = dst.gl_scissor_to_topdown(gl_scissor);
        let region = dst_topdown_region(dst.width, dst.height, dst_gl_rect).intersect(scissor);
        if region.is_empty() {
            return;
        }
        let src_plane = src.colors[0].as_ref().unwrap();
        let (sx, sy, sw, sh) = (
            src_gl_rect[0] as f32,
            src_gl_rect[1] as f32,
            src_gl_rect[2] as f32,
            src_gl_rect[3] as f32,
        );
        let (dx, dy, dw, dh) = (
            dst_gl_rect[0] as f32,
            dst_gl_rect[1] as f32,
            dst_gl_rect[2] as f32,
            dst_gl_rect[3] as f32,
        );
        let (dst_width, dst_height) = (dst.width, dst.height);
        let dst_plane = dst.colors[0].as_mut().unwrap();
        for py in region.y..region.y + region.h {
            let gl_y = dst_height as f32 - py as f32 - 0.5;
            let v = (gl_y - dy) / dh;
            let src_td_y = src.height as f32 - (sy + v * sh);
            for px in region.x..region.x + region.w {
                let gl_x = px as f32 + 0.5;
                let u = (gl_x - dx) / dw;
                let src_td_x = sx + u * sw;
                let rgba = if linear {
                    sample_bilinear(src_plane, src.width, src.height, src_td_x, src_td_y)
                } else {
                    sample_nearest(src_plane, src.width, src.height, src_td_x, src_td_y)
                };
                dst_plane.write_rgba(
                    py as usize * dst_width as usize + px as usize,
                    rgba,
                    [true; 4],
                );
            }
        }
    }

    /// Seeds a target whose pixels vary per index, so copies cannot alias by luck.
    fn seeded(width: u32, height: u32) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, false, false).unwrap();
        let plane = target.colors[0].as_mut().unwrap();
        for idx in 0..(width * height) as usize {
            let v = (idx % 5) as f32 / 5.0;
            plane.write_rgba(idx, [v, 1.0 - v, 0.25, 1.0], [true; 4]);
        }
        target
    }

    fn blit_pair(
        dst_width: u32,
        dst_height: u32,
        src_rect: [i32; 4],
        dst_rect: [i32; 4],
        linear: bool,
        scissor: Option<Rect>,
    ) -> (RenderTarget, RenderTarget) {
        let src = seeded(4, 3);
        let mut expected = RenderTarget::new(dst_width, dst_height, false, false).unwrap();
        let mut actual = expected.clone();
        for target in [&mut expected, &mut actual] {
            target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        }
        blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
        actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
        (actual, expected)
    }

    #[test]
    fn blit_1to1_row_copy_matches_per_pixel_reference() {
        let cases = [
            (4, 3, [0, 0, 4, 3], [0, 0, 4, 3], None),
            (4, 3, [1, 1, 2, 2], [2, 0, 2, 2], None),
            (
                4,
                3,
                [0, 0, 3, 2],
                [1, 1, 3, 2],
                Some(Rect {
                    x: 2,
                    y: 1,
                    w: 2,
                    h: 2,
                }),
            ),
            (6, 5, [0, 0, 4, 3], [1, 1, 4, 3], None),
            // A rect that leaves the target keeps the clipped per-pixel path.
            (4, 3, [0, 0, 4, 3], [2, 0, 4, 3], None),
        ];
        for (dw, dh, src_rect, dst_rect, scissor) in cases {
            let (actual, expected) = blit_pair(dw, dh, src_rect, dst_rect, false, scissor);
            assert_eq!(
                actual.primary_rgba8().unwrap(),
                expected.primary_rgba8().unwrap(),
                "case {src_rect:?} -> {dst_rect:?} scissor {scissor:?}"
            );
        }
    }

    #[test]
    fn blit_flip_and_linear_keep_per_pixel_reference() {
        let cases = [
            ([0, 3, 4, -3], [0, 0, 4, 3], false),
            ([0, 0, 4, 3], [0, 0, 4, 3], true),
        ];
        for (src_rect, dst_rect, linear) in cases {
            let (actual, expected) = blit_pair(4, 3, src_rect, dst_rect, linear, None);
            assert_eq!(
                actual.primary_rgba8().unwrap(),
                expected.primary_rgba8().unwrap(),
                "case {src_rect:?} -> {dst_rect:?} linear {linear}"
            );
        }
    }

    fn seeded_rgba8(width: u32, height: u32) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, false, false).unwrap();
        if let Some(ColorPlane::Rgba8(bytes)) = target.colors[0].as_mut() {
            for (i, px) in bytes.bytes.chunks_exact_mut(4).enumerate() {
                let k = i as u32;
                px[0] = (k.wrapping_mul(37) % 256) as u8;
                px[1] = (k.wrapping_mul(73).wrapping_add(11) % 256) as u8;
                px[2] = (255 - k.wrapping_mul(29) % 256) as u8;
                px[3] = (k.wrapping_mul(17).wrapping_add(200) % 256) as u8;
            }
        }
        target
    }

    fn blit_sized_pair(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        src_rect: [i32; 4],
        dst_rect: [i32; 4],
        linear: bool,
        scissor: Option<Rect>,
    ) -> (RenderTarget, RenderTarget) {
        let src = seeded_rgba8(src_w, src_h);
        let mut expected = RenderTarget::new(dst_w, dst_h, false, false).unwrap();
        let mut actual = expected.clone();
        for target in [&mut expected, &mut actual] {
            target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        }
        blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
        actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
        (actual, expected)
    }

    fn assert_rgba8_within(actual: &[u8], expected: &[u8], tolerance: u8, context: &str) {
        assert_eq!(actual.len(), expected.len(), "{context}: length");
        for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
            assert!(
                a.abs_diff(*e) <= tolerance,
                "{context}: byte {i} differs: {a} vs {e}"
            );
        }
    }

    #[test]
    fn blit_scaled_rgba8_fast_paths_match_reference() {
        let cases = [
            (4, 3, 8, 6, [0, 0, 4, 3], [0, 0, 8, 6], false, None),
            (4, 3, 8, 6, [0, 0, 4, 3], [0, 0, 8, 6], true, None),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], false, None),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], true, None),
            (4, 3, 8, 6, [0, 3, 4, -3], [0, 0, 8, 6], false, None),
            (4, 3, 8, 6, [0, 3, 4, -3], [0, 0, 8, 6], true, None),
            (4, 3, 8, 6, [0, 0, 4, 3], [0, 6, 8, -6], false, None),
            (4, 3, 8, 6, [0, 0, 4, 3], [0, 6, 8, -6], true, None),
            (
                4,
                3,
                8,
                6,
                [0, 0, 4, 3],
                [0, 0, 8, 6],
                false,
                Some(Rect {
                    x: 2,
                    y: 1,
                    w: 5,
                    h: 3,
                }),
            ),
            (
                4,
                3,
                8,
                6,
                [0, 0, 4, 3],
                [0, 0, 8, 6],
                true,
                Some(Rect {
                    x: 2,
                    y: 1,
                    w: 5,
                    h: 3,
                }),
            ),
            (4, 3, 6, 5, [0, 0, 4, 3], [1, 1, 4, 3], true, None),
            (4, 3, 4, 3, [0, 0, 4, 3], [2, 0, 4, 3], true, None),
            (4, 3, 8, 6, [1, 0, 5, 3], [0, 0, 8, 6], true, None),
            (4, 3, 8, 6, [1, 0, 5, 3], [0, 0, 8, 6], false, None),
            (4, 3, 10, 8, [0, 0, 4, 3], [0, 0, 8, 6], true, None),
        ];
        for (sw, sh, dw, dh, src_rect, dst_rect, linear, scissor) in cases {
            let (actual, expected) =
                blit_sized_pair(sw, sh, dw, dh, src_rect, dst_rect, linear, scissor);
            let tolerance = u8::from(linear);
            assert_rgba8_within(
                actual.primary_rgba8().unwrap(),
                expected.primary_rgba8().unwrap(),
                tolerance,
                &format!(
                    "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear} scissor {scissor:?}"
                ),
            );
        }
    }

    #[test]
    fn blit_exact_2x_matches_fixed_point_reference() {
        for (sw, sh) in [(1u32, 1u32), (2, 1), (1, 2), (2, 2), (3, 2), (5, 4)] {
            let src = seeded_rgba8(sw, sh);
            let mut actual = RenderTarget::new(sw * 2, sh * 2, false, false).unwrap();
            actual.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
            actual.blit_color_from(
                &src,
                0,
                0,
                [0, 0, sw as i32, sh as i32],
                [0, 0, (sw * 2) as i32, (sh * 2) as i32],
                true,
                None,
            );
            let src_bytes = src.primary_rgba8().unwrap();
            let dst_bytes = actual.primary_rgba8().unwrap();
            let texel = |x: i32, y: i32| -> [u8; 4] {
                if x < 0 || y < 0 || x >= sw as i32 || y >= sh as i32 {
                    return [0; 4];
                }
                let at = (y as usize * sw as usize + x as usize) * 4;
                let px = &src_bytes[at..at + 4];
                [px[0], px[1], px[2], px[3]]
            };
            for py in 0..sh * 2 {
                for px in 0..sw * 2 {
                    let wx1 = if px % 2 == 0 { 192 } else { 64 };
                    let wy1 = if py % 2 == 0 { 192 } else { 64 };
                    let x0 = if px % 2 == 0 {
                        px as i32 / 2 - 1
                    } else {
                        px as i32 / 2
                    };
                    let y0 = if py % 2 == 0 {
                        py as i32 / 2 - 1
                    } else {
                        py as i32 / 2
                    };
                    let c00 = texel(x0, y0);
                    let c10 = texel(x0 + 1, y0);
                    let c01 = texel(x0, y0 + 1);
                    let c11 = texel(x0 + 1, y0 + 1);
                    let at = (py as usize * (sw * 2) as usize + px as usize) * 4;
                    for ch in 0..4 {
                        let top =
                            (u32::from(c00[ch]) * (256 - wx1) + u32::from(c10[ch]) * wx1 + 128)
                                >> 8;
                        let bot =
                            (u32::from(c01[ch]) * (256 - wx1) + u32::from(c11[ch]) * wx1 + 128)
                                >> 8;
                        let expected = ((top * (256 - wy1) + bot * wy1 + 128) >> 8) as u8;
                        assert_eq!(
                            dst_bytes[at + ch],
                            expected,
                            "{sw}x{sh} px ({px},{py}) ch {ch}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn new_rejects_oversized_and_allows_empty() {
        assert!(RenderTarget::new(MAX_TARGET_DIM + 1, 1, false, false).is_err());
        assert!(RenderTarget::new(1, MAX_TARGET_DIM + 1, false, false).is_err());
        let empty = RenderTarget::new(0, 0, true, true).unwrap();
        assert_eq!(empty.byte_size(), 0);
    }

    #[test]
    fn clean_bitset_tracks_whole_plane_clears_only() {
        let mut t = RenderTarget::new(64, 48, true, true).unwrap();
        for ty in 0..2 {
            for tx in 0..2 {
                assert!(t.is_color0_tile_clean(tx, ty));
                assert!(t.is_depth_tile_clean(tx, ty));
                assert!(t.is_stencil_tile_clean(tx, ty));
            }
        }
        assert_eq!(t.clear_color0_val(), [0, 0, 0, 0]);
        assert_eq!(t.clear_depth_val(), 1.0);
        assert_eq!(t.clear_stencil_val(), 0);

        t.clear_color_attachment(0, [0.25, 0.5, 0.75, 1.0], [true; 4], None);
        assert!(t.is_color0_tile_clean(0, 0));
        assert_eq!(t.clear_color0_val(), [64, 128, 191, 255]);
        // A scissored or masked clear leaves no single value behind.
        t.clear_color_attachment(
            0,
            [1.0, 0.0, 0.0, 1.0],
            [true; 4],
            Some(Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            }),
        );
        assert!(!t.is_color0_tile_clean(0, 0));
        t.clear_color_attachment(0, [0.0, 1.0, 0.0, 1.0], [false, true, false, false], None);
        assert!(!t.is_color0_tile_clean(0, 0));

        t.clear_depth(0.25, true, None);
        assert!(t.is_depth_tile_clean(0, 0));
        assert_eq!(t.clear_depth_val(), 0.25);
        t.clear_depth(
            0.5,
            true,
            Some(Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            }),
        );
        assert!(!t.is_depth_tile_clean(0, 0));

        t.clear_stencil(0xAB, 0xFF, None);
        assert!(t.is_stencil_tile_clean(0, 0));
        assert_eq!(t.clear_stencil_val(), 0xAB);
        t.clear_stencil(0xCD, 0x0F, None);
        assert!(!t.is_stencil_tile_clean(0, 0));

        t.invalidate_all_clean();
        assert!(!t.is_color0_tile_clean(0, 0));
        assert!(!t.is_depth_tile_clean(0, 0));
        assert!(!t.is_stencil_tile_clean(0, 0));
        // A resize reallocates every plane at its allocation value, so the bits return.
        t.resize(32, 32).unwrap();
        assert!(t.is_color0_tile_clean(0, 0));
        assert!(t.is_depth_tile_clean(0, 0));
        assert!(t.is_stencil_tile_clean(0, 0));
    }

    #[test]
    fn hiz_starts_valid_and_follows_whole_plane_clears() {
        let mut t = RenderTarget::new(64, 48, true, false).unwrap();
        // Every tile of a fresh depth plane holds 1.0, so its bound is the clear value.
        assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
        assert_eq!(t.tile_hiz_max(1, 1), Some([1.0; 16]));
        t.clear_depth(0.25, true, None);
        assert_eq!(t.tile_hiz_max(1, 0), Some([0.25; 16]));
        // A scissored clear changes an unknown subset, so every bound is dropped.
        t.clear_depth(
            0.5,
            true,
            Some(Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            }),
        );
        assert_eq!(t.tile_hiz_max(0, 0), None);
        assert_eq!(t.tile_hiz_max(1, 1), None);
        // A resize reallocates the depth plane at 1.0, so the bounds return valid.
        t.resize(32, 32).unwrap();
        assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
    }

    #[test]
    fn hiz_helpers_store_and_drop_a_tile_bound() {
        let mut t = RenderTarget::new(64, 64, true, false).unwrap();
        // A clean tile always reports its exact clear value, so dirty both before storing.
        t.mark_depth_dirty(Rect {
            x: 0,
            y: 0,
            w: 64,
            h: 32,
        });
        assert!(!t.is_depth_tile_clean(0, 0));
        assert!(!t.is_depth_tile_clean(1, 0));
        // The fresh bound survives the dirty bit until a draw stores a tighter one.
        assert_eq!(t.tile_hiz_max(0, 0), Some([1.0; 16]));
        let blocks: [f32; 16] = core::array::from_fn(|i| i as f32 / 16.0);
        t.set_tile_hiz_max(0, 0, blocks);
        t.set_tile_hiz_max(1, 0, blocks);
        assert_eq!(t.tile_hiz_max(0, 0), Some(blocks));
        t.invalidate_tile_hiz(0, 0);
        assert_eq!(t.tile_hiz_max(0, 0), None);
        assert_eq!(t.tile_hiz_max(1, 0), Some(blocks));
        t.invalidate_hiz();
        assert_eq!(t.tile_hiz_max(1, 0), None);
    }

    #[test]
    fn hiz_is_absent_without_a_depth_plane() {
        let t = RenderTarget::new(32, 32, false, false).unwrap();
        assert_eq!(t.tile_hiz_max(0, 0), None);
    }

    #[test]
    fn byte_size_sums_planes() {
        let target = RenderTarget::new(2, 3, true, true).unwrap();
        assert_eq!(target.byte_size(), 24 + 24 + 6);
    }

    #[test]
    fn resize_reallocates_existing_planes() {
        let mut target = RenderTarget::new(1, 1, true, true).unwrap();
        target.resize(4, 2).unwrap();
        assert_eq!(target.byte_size(), 4 * 2 * 4 + 4 * 2 * 4 + 4 * 2);
        assert!(target.resize(MAX_TARGET_DIM + 1, 2).is_err());
    }

    #[test]
    fn gl_scissor_converts_and_clamps() {
        let target = RenderTarget::new(4, 4, false, false).unwrap();
        assert_eq!(
            target.gl_scissor_to_topdown(Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            })),
            Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            }
        );
        assert_eq!(
            target.gl_scissor_to_topdown(Some(Rect {
                x: -2,
                y: -2,
                w: 3,
                h: 3
            })),
            Rect {
                x: 0,
                y: 3,
                w: 1,
                h: 1
            }
        );
        assert_eq!(
            target.gl_scissor_to_topdown(None),
            Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4
            }
        );
    }

    #[test]
    fn clear_color_respects_mask() {
        let mut target = RenderTarget::new(1, 1, false, false).unwrap();
        target.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(0, [0.2, 0.4, 0.6, 0.8], [true; 4]);
        target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true, false, false, false], None);
        let bytes = target.primary_rgba8().unwrap();
        assert_eq!(bytes, &[255, 102, 153, 204][..]);
    }

    #[test]
    fn clear_color_scissor_is_bottom_left() {
        let mut target = RenderTarget::new(4, 4, false, false).unwrap();
        target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
        target.clear_color_attachment(
            0,
            [1.0, 1.0, 1.0, 1.0],
            [true; 4],
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            }),
        );
        let bytes = target.primary_rgba8().unwrap();
        let pixel = |x: usize, y: usize| {
            let b = (y * 4 + x) * 4;
            [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
        };
        assert_eq!(pixel(1, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(2, 2), [255, 255, 255, 255]);
        assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(1, 3), [0, 0, 0, 255]);
    }

    #[test]
    fn clear_depth_honors_mask_and_scissor() {
        let mut target = RenderTarget::new(2, 2, true, false).unwrap();
        target.clear_depth(
            0.5,
            true,
            Some(Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            }),
        );
        let depth = target.depth.as_ref().unwrap();
        assert_eq!(depth[2], 0.5);
        assert_eq!(depth[0], 1.0);
        target.clear_depth(0.0, false, None);
        assert_eq!(target.depth.as_ref().unwrap()[2], 0.5);
    }

    #[test]
    fn deferred_depth_clear_writes_only_when_materialized() {
        let mut target = RenderTarget::new(64, 64, true, false).unwrap();
        target.clear_depth(0.25, true, None);
        assert!(target.is_depth_deferred());
        // Negative control: the backing plane still holds its allocation value.
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
        target.materialize_depth();
        assert!(!target.is_depth_deferred());
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.25));
        // A second whole-plane clear replaces the value without touching the plane.
        target.clear_depth(0.75, true, None);
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.25));
        target.materialize_all();
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.75));
    }

    #[test]
    fn deferred_stencil_clear_writes_only_when_materialized() {
        let mut target = RenderTarget::new(64, 64, false, true).unwrap();
        target.clear_stencil(0x5A, 0xFF, None);
        assert!(target.is_stencil_deferred());
        assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0));
        target.materialize_stencil();
        assert!(!target.is_stencil_deferred());
        assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0x5A));
    }

    #[test]
    fn a_partial_clear_materializes_the_deferred_plane_first() {
        let mut target = RenderTarget::new(64, 64, true, true).unwrap();
        target.clear_depth(0.25, true, None);
        target.clear_stencil(0x11, 0xFF, None);
        target.clear_depth(
            0.75,
            true,
            Some(Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            }),
        );
        target.clear_stencil(
            0x22,
            0xFF,
            Some(Rect {
                x: 0,
                y: 0,
                w: 4,
                h: 4,
            }),
        );
        assert!(!target.is_depth_deferred());
        assert!(!target.is_stencil_deferred());
        let depth = target.depth.as_ref().unwrap();
        assert_eq!(depth[60 * 64], 0.75);
        assert_eq!(depth[63], 0.25);
        let stencil = target.stencil.as_ref().unwrap();
        assert_eq!(stencil[60 * 64], 0x22);
        assert_eq!(stencil[63], 0x11);
    }

    #[test]
    fn resize_drops_the_deferred_clear_flags() {
        let mut target = RenderTarget::new(8, 8, true, true).unwrap();
        target.clear_depth(0.25, true, None);
        target.clear_stencil(7, 0xFF, None);
        target.resize(16, 16).unwrap();
        assert!(!target.is_depth_deferred());
        assert!(!target.is_stencil_deferred());
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
        assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0));
    }

    #[test]
    fn clear_stencil_honors_write_mask() {
        let mut target = RenderTarget::new(1, 1, false, true).unwrap();
        target.clear_stencil(0xFF, 0xFF, None);
        target.clear_stencil(0x00, 0x0F, None);
        assert_eq!(target.stencil.as_ref().unwrap()[0], 0xF0);
    }

    fn pixel_at(bytes: &[u8], width: usize, x: usize, y: usize) -> [u8; 4] {
        let b = (y * width + x) * 4;
        [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
    }

    #[test]
    fn clear_color_full_fills_every_pixel() {
        let mut target = RenderTarget::new(3, 2, false, false).unwrap();
        target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
        assert_eq!(target.primary_rgba8().unwrap(), [0u8, 0, 0, 255].repeat(6));
        target.clear_color_attachment(0, [1.0, 1.0, 1.0, 1.0], [true; 4], None);
        assert_eq!(target.primary_rgba8().unwrap(), [255u8; 4].repeat(6));
        // Non-uniform channels must take the per-pixel copy path.
        target.clear_color_attachment(0, [1.0, 0.5, 0.25, 1.0], [true; 4], None);
        assert_eq!(
            target.primary_rgba8().unwrap(),
            [255u8, 128, 64, 255].repeat(6)
        );
    }

    #[test]
    fn fill_rgba8_rect_matches_reference_on_odd_widths() {
        let patterns = [[0u8; 4], [7; 4], [13, 13, 26, 255], [1, 2, 3, 4]];
        for width in [0u32, 1, 3, 5, 7, 15, 17, 63, 64, 65] {
            for height in [0u32, 1, 3] {
                let len = width as usize * height as usize * 4;
                for packed in patterns {
                    let mut buf = vec![0xA5u8; len];
                    let rect = Rect {
                        x: 0,
                        y: 0,
                        w: width as i32,
                        h: height as i32,
                    };
                    fill_rgba8_rect(&mut buf, width, height, rect, packed);
                    assert_eq!(buf.len(), len);
                    for (i, byte) in buf.iter().enumerate() {
                        assert_eq!(
                            *byte,
                            packed[i % 4],
                            "width={width} height={height} packed={packed:?} byte={i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fill_rgba8_rect_scissored_offset_matches_reference() {
        for width in [5u32, 7, 15, 17, 63, 64, 65] {
            let height = 4u32;
            let rects = [
                Rect {
                    x: 1,
                    y: 1,
                    w: width as i32 - 2,
                    h: 2,
                },
                Rect {
                    x: 3,
                    y: 0,
                    w: width as i32 - 3,
                    h: 1,
                },
                Rect {
                    x: 0,
                    y: 1,
                    w: width as i32,
                    h: 3,
                },
            ];
            for packed in [[9u8; 4], [13, 13, 26, 255], [1, 2, 3, 4]] {
                for rect in rects {
                    let mut buf: Vec<u8> = (0..width as usize * height as usize * 4)
                        .map(|i| (i as u8).wrapping_mul(37).wrapping_add(11))
                        .collect();
                    let before = buf.clone();
                    fill_rgba8_rect(&mut buf, width, height, rect, packed);
                    for y in 0..height as i32 {
                        for x in 0..width as i32 {
                            let base = (y as usize * width as usize + x as usize) * 4;
                            let inside = x >= rect.x
                                && x < rect.x + rect.w
                                && y >= rect.y
                                && y < rect.y + rect.h;
                            let want = if inside {
                                packed
                            } else {
                                [
                                    before[base],
                                    before[base + 1],
                                    before[base + 2],
                                    before[base + 3],
                                ]
                            };
                            assert_eq!(
                                &buf[base..base + 4],
                                &want,
                                "width={width} rect={rect:?} packed={packed:?} ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn force_opaque_alpha_rect_only_touches_its_rows() {
        let mut target = RenderTarget::new(3, 2, false, false).unwrap();
        target.clear_color_attachment(0, [0.5, 0.5, 0.5, 0.0], [true; 4], None);
        // Top-down row 1 only, columns 0..2.
        target.force_opaque_alpha_rect(Rect {
            x: 0,
            y: 1,
            w: 2,
            h: 1,
        });
        let bytes = target.primary_rgba8().unwrap();
        assert_eq!(pixel_at(bytes, 3, 0, 0), [128, 128, 128, 0]);
        assert_eq!(pixel_at(bytes, 3, 1, 0), [128, 128, 128, 0]);
        assert_eq!(pixel_at(bytes, 3, 0, 1), [128, 128, 128, 255]);
        assert_eq!(pixel_at(bytes, 3, 1, 1), [128, 128, 128, 255]);
        assert_eq!(pixel_at(bytes, 3, 2, 1), [128, 128, 128, 0]);
        // An out-of-bounds rect is ignored.
        target.force_opaque_alpha_rect(Rect {
            x: 2,
            y: 0,
            w: 4,
            h: 1,
        });
        assert_eq!(
            pixel_at(target.primary_rgba8().unwrap(), 3, 2, 0),
            [128, 128, 128, 0]
        );
    }

    fn write_plane_bytes(target: &mut RenderTarget, pattern: impl Fn(usize) -> u8) {
        let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_mut() else {
            panic!("primary plane is not RGBA8");
        };
        for (index, byte) in plane.bytes.iter_mut().enumerate() {
            *byte = pattern(index);
        }
    }

    /// Asserts every RGB channel survived and each alpha matched `expected_alpha`.
    fn assert_rgb_preserved(
        before: &[u8],
        after: &[u8],
        width: usize,
        height: usize,
        expected_alpha: impl Fn(usize, usize) -> u8,
    ) {
        for y in 0..height {
            for x in 0..width {
                let base = (y * width + x) * 4;
                assert_eq!(
                    &after[base..base + 3],
                    &before[base..base + 3],
                    "({x},{y}) RGB"
                );
                assert_eq!(after[base + 3], expected_alpha(x, y), "({x},{y}) alpha");
            }
        }
    }

    #[test]
    fn force_opaque_alpha_sets_alpha_only_on_odd_widths() {
        for srgb in [false, true] {
            let formats = [if srgb {
                ColorFormat::Srgb8Alpha8
            } else {
                ColorFormat::Rgba8
            }];
            let mut target =
                RenderTarget::with_colors(5, 3, &formats, false, false).expect("target");
            write_plane_bytes(&mut target, |i| (i as u8).wrapping_mul(37).wrapping_add(11));
            let before = target.primary_rgba8().unwrap().to_vec();
            target.force_opaque_alpha();
            let after = target.primary_rgba8().unwrap();
            assert_eq!(after.len(), 5 * 3 * 4);
            assert_rgb_preserved(&before, after, 5, 3, |_, _| 255);
        }
    }

    #[test]
    fn force_opaque_alpha_rect_sets_alpha_only_inside_an_odd_width_rect() {
        let mut target = RenderTarget::new(9, 3, false, false).unwrap();
        write_plane_bytes(&mut target, |i| (i as u8).wrapping_mul(53).wrapping_add(3));
        let before = target.primary_rgba8().unwrap().to_vec();
        // Rows 1..3, columns 1..8: 28 bytes per row, so one 16-byte step plus a tail.
        target.force_opaque_alpha_rect(Rect {
            x: 1,
            y: 1,
            w: 7,
            h: 2,
        });
        let after = target.primary_rgba8().unwrap();
        let inside = |x: usize, y: usize| (1..8).contains(&x) && (1..3).contains(&y);
        assert_rgb_preserved(&before, after, 9, 3, |x, y| {
            if inside(x, y) {
                255
            } else {
                before[(y * 9 + x) * 4 + 3]
            }
        });
    }

    #[test]
    fn resize_zero_fills_alpha_so_callers_must_reforce_it() {
        let mut target = RenderTarget::new(2, 2, false, false).unwrap();
        target.force_opaque_alpha();
        assert!(target
            .primary_rgba8()
            .unwrap()
            .iter()
            .skip(3)
            .step_by(4)
            .all(|a| *a == 255));
        target.resize(4, 4).unwrap();
        // A resized plane is freshly zeroed, which is why `GlContext::resize` re-forces alpha.
        let resized = target.primary_rgba8().unwrap();
        assert_eq!(resized.len(), 4 * 4 * 4);
        assert!(resized.iter().skip(3).step_by(4).all(|a| *a == 0));
        target.force_opaque_alpha();
        assert!(target
            .primary_rgba8()
            .unwrap()
            .iter()
            .skip(3)
            .step_by(4)
            .all(|a| *a == 255));
    }

    #[test]
    fn clear_color_scissor_fills_rows_only() {
        let mut target = RenderTarget::new(3, 3, false, false).unwrap();
        target.clear_color_attachment(0, [0.0, 0.0, 0.0, 1.0], [true; 4], None);
        // GL scissor y=1..3 maps to top-down rows 0..2, x=1..3.
        target.clear_color_attachment(
            0,
            [1.0, 1.0, 1.0, 1.0],
            [true; 4],
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            }),
        );
        let bytes = target.primary_rgba8().unwrap();
        assert_eq!(pixel_at(bytes, 3, 1, 0), [255; 4]);
        assert_eq!(pixel_at(bytes, 3, 2, 1), [255; 4]);
        assert_eq!(pixel_at(bytes, 3, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel_at(bytes, 3, 0, 1), [0, 0, 0, 255]);
        assert_eq!(pixel_at(bytes, 3, 1, 2), [0, 0, 0, 255]);
        assert_eq!(pixel_at(bytes, 3, 2, 2), [0, 0, 0, 255]);

        // A non-uniform color inside the same scissor keeps the outside untouched.
        target.clear_color_attachment(
            0,
            [1.0, 0.5, 0.25, 1.0],
            [true; 4],
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2,
            }),
        );
        let bytes = target.primary_rgba8().unwrap();
        assert_eq!(pixel_at(bytes, 3, 1, 0), [255, 128, 64, 255]);
        assert_eq!(pixel_at(bytes, 3, 2, 1), [255, 128, 64, 255]);
        assert_eq!(pixel_at(bytes, 3, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel_at(bytes, 3, 2, 2), [0, 0, 0, 255]);
    }

    #[test]
    fn clear_color_partial_mask_keeps_other_channels() {
        let mut target = RenderTarget::new(2, 1, false, false).unwrap();
        target.clear_color_attachment(0, [0.2, 0.4, 0.6, 0.8], [true; 4], None);
        let before = target.primary_rgba8().unwrap().to_vec();
        assert_eq!(pixel_at(&before, 2, 0, 0), [51, 102, 153, 204]);
        target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true, false, true, false], None);
        let bytes = target.primary_rgba8().unwrap();
        assert_eq!(pixel_at(bytes, 2, 0, 0), [255, 102, 0, 204]);
        assert_eq!(pixel_at(bytes, 2, 1, 0), [255, 102, 0, 204]);
        // An all-false mask is a no-op.
        let before = target.primary_rgba8().unwrap().to_vec();
        target.clear_color_attachment(0, [0.0; 4], [false; 4], None);
        assert_eq!(target.primary_rgba8().unwrap(), &before[..]);
    }

    #[test]
    fn clear_color_matches_reference_for_mask_and_scissor() {
        let width = 5u32;
        let height = 4u32;
        let cases = [
            (None, [true; 4], [0.25, 0.5, 0.75, 1.0]),
            (None, [true, false, true, false], [0.1, 0.2, 0.3, 0.4]),
            (
                Some(Rect {
                    x: 1,
                    y: 1,
                    w: 3,
                    h: 2,
                }),
                [true; 4],
                [0.9, 0.8, 0.7, 0.6],
            ),
            (
                Some(Rect {
                    x: 0,
                    y: 0,
                    w: 2,
                    h: 2,
                }),
                [false, true, false, true],
                [0.3, 0.6, 0.2, 0.8],
            ),
        ];
        for (scissor, mask, rgba) in cases {
            let mut target = RenderTarget::new(width, height, false, false).unwrap();
            // Seed a deterministic pattern so partial-mask cases have channels to keep.
            {
                let plane = target.colors[0].as_mut().unwrap();
                for idx in 0..(width * height) as usize {
                    let v = (idx % 7) as f32 / 7.0;
                    plane.write_rgba(idx, [v, 1.0 - v, v * 0.5, 1.0], [true; 4]);
                }
            }
            let mut expected = target.primary_rgba8().unwrap().to_vec();
            let rect = target.gl_scissor_to_topdown(scissor);
            for y in rect.y..rect.y + rect.h {
                for x in rect.x..rect.x + rect.w {
                    let base = (y as usize * width as usize + x as usize) * 4;
                    for ch in 0..4 {
                        if mask[ch] {
                            expected[base + ch] = to_u8(rgba[ch]);
                        }
                    }
                }
            }
            target.clear_color_attachment(0, rgba, mask, scissor);
            assert_eq!(target.primary_rgba8().unwrap(), &expected[..]);
        }
    }

    #[test]
    fn write_rgba_full_mask_matches_per_channel_writes() {
        let colors = [[0.2, 0.4, 0.6, 0.8], [1.0, 0.0, 0.5, 0.25], [0.0; 4]];
        let mut full = RenderTarget::new(3, 1, false, false).unwrap();
        let mut per_channel = RenderTarget::new(3, 1, false, false).unwrap();
        for (idx, rgba) in colors.iter().enumerate() {
            full.colors[0]
                .as_mut()
                .unwrap()
                .write_rgba(idx, *rgba, [true; 4]);
            // Four masked writes take the per-channel path the fast path replaces.
            for ch in 0..4 {
                let mut mask = [false; 4];
                mask[ch] = true;
                per_channel.colors[0]
                    .as_mut()
                    .unwrap()
                    .write_rgba(idx, *rgba, mask);
            }
        }
        assert_eq!(
            full.primary_rgba8().unwrap(),
            per_channel.primary_rgba8().unwrap()
        );
    }

    #[test]
    fn clear_color_rgba32f_full_and_scissored() {
        let mut target = RenderTarget::new(2, 2, false, false).unwrap();
        target.colors[0] = Some(ColorPlane::new_rgba32f(2, 2));
        let color = [0.25, -2.0, 3.0, 1.5];
        target.clear_color_attachment(0, color, [true; 4], None);
        let plane = target.colors[0].as_ref().unwrap();
        assert_eq!(plane.read_rgba(0), color);
        assert_eq!(plane.read_rgba(3), color);

        // GL scissor y=1..2 in a 2-row target is top-down row 0, x=0..1.
        target.clear_color_attachment(
            0,
            [0.0; 4],
            [true; 4],
            Some(Rect {
                x: 0,
                y: 1,
                w: 1,
                h: 1,
            }),
        );
        let plane = target.colors[0].as_ref().unwrap();
        assert_eq!(plane.read_rgba(0), [0.0; 4]);
        assert_eq!(plane.read_rgba(1), color);
        assert_eq!(plane.read_rgba(2), color);
    }

    #[test]
    fn clear_color_rgba32f_partial_mask() {
        let mut target = RenderTarget::new(2, 1, false, false).unwrap();
        target.colors[0] = Some(ColorPlane::new_rgba32f(2, 1));
        target.clear_color_attachment(0, [1.0, 2.0, 3.0, 4.0], [true; 4], None);
        target.clear_color_attachment(
            0,
            [-1.0, -2.0, -3.0, -4.0],
            [false, true, false, true],
            None,
        );
        let plane = target.colors[0].as_ref().unwrap();
        assert_eq!(plane.read_rgba(0), [1.0, -2.0, 3.0, -4.0]);
        assert_eq!(plane.read_rgba(1), [1.0, -2.0, 3.0, -4.0]);
    }

    #[test]
    fn clear_color_rgba32f_masked_scissor_matches_reference() {
        let (width, height) = (5u32, 4u32);
        let scissor = Some(Rect {
            x: 1,
            y: 1,
            w: 3,
            h: 2,
        });
        let mask = [true, false, true, false];
        let rgba = [-0.5, 0.25, 3.0, 0.75];
        let mut target = RenderTarget::new(width, height, false, false).unwrap();
        target.colors[0] = Some(ColorPlane::new_rgba32f(width, height));
        {
            let plane = target.colors[0].as_mut().unwrap();
            for idx in 0..(width * height) as usize {
                let v = idx as f32;
                plane.write_rgba(idx, [v, -v, v * 0.5, 1.0], [true; 4]);
            }
        }
        let mut expected = target.clone();
        let rect = target.gl_scissor_to_topdown(scissor);
        {
            let plane = expected.colors[0].as_mut().unwrap();
            for y in rect.y..rect.y + rect.h {
                for x in rect.x..rect.x + rect.w {
                    let idx = (y as u32 * width + x as u32) as usize;
                    let mut px = plane.read_rgba(idx);
                    for (ch, enabled) in mask.into_iter().enumerate() {
                        if enabled {
                            px[ch] = rgba[ch];
                        }
                    }
                    plane.write_rgba(idx, px, [true; 4]);
                }
            }
        }
        target.clear_color_attachment(0, rgba, mask, scissor);
        let actual = target.colors[0].as_ref().unwrap();
        let expected = expected.colors[0].as_ref().unwrap();
        for idx in 0..(width * height) as usize {
            assert_bits(actual.read_rgba(idx), expected.read_rgba(idx));
        }
    }

    #[test]
    fn clear_color_rgba32f_zero_fill_preserves_signed_zero() {
        let (width, height) = (7u32, 5u32);
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        // Negative zero is not the bulk zero fill: every channel bit must survive.
        target.clear_color_attachment(0, [-0.0, 0.0, 0.0, 0.0], [true; 4], None);
        let plane = target.colors[0].as_ref().unwrap();
        for idx in 0..(width * height) as usize {
            assert_bits(plane.read_rgba(idx), [-0.0, 0.0, 0.0, 0.0]);
        }
        // A positive-zero clear takes the bulk zero path and leaves +0.0 bits.
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        let plane = target.colors[0].as_ref().unwrap();
        for idx in 0..(width * height) as usize {
            assert_bits(plane.read_rgba(idx), [0.0; 4]);
        }
    }

    #[test]
    fn clear_color_rgba32f_nonzero_fill_matches_reference_on_odd_widths() {
        let colors = [
            [0.25, -2.0, 3.0, 1.5],
            [f32::NAN, f32::INFINITY, -0.0, f32::NEG_INFINITY],
            [0.5; 4],
        ];
        for width in [1u32, 2, 3, 5, 7, 15, 16, 17, 33] {
            for height in [1u32, 2, 5] {
                for rgba in colors {
                    let mut target = RenderTarget::with_colors(
                        width,
                        height,
                        &[ColorFormat::Rgba32F],
                        false,
                        false,
                    )
                    .unwrap();
                    if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
                        buf.fill(-7.5);
                    }
                    target.clear_color_attachment(0, rgba, [true; 4], None);
                    let plane = target.colors[0].as_ref().unwrap();
                    for idx in 0..(width * height) as usize {
                        assert_bits(plane.read_rgba(idx), rgba);
                    }
                }
            }
        }
        let (width, height) = (17u32, 5u32);
        let rgba = [0.125, -3.5, 7.0, 0.5];
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
            buf.fill(-7.5);
        }
        let scissor = Some(Rect {
            x: 2,
            y: 1,
            w: 13,
            h: 3,
        });
        target.clear_color_attachment(0, rgba, [true; 4], scissor);
        let rect = target.gl_scissor_to_topdown(scissor);
        let plane = target.colors[0].as_ref().unwrap();
        for y in 0..height {
            for x in 0..width {
                let inside = x >= rect.x as u32
                    && x < (rect.x + rect.w) as u32
                    && y >= rect.y as u32
                    && y < (rect.y + rect.h) as u32;
                let expected = if inside { rgba } else { [-7.5; 4] };
                assert_bits(plane.read_rgba((y * width + x) as usize), expected);
            }
        }
    }

    #[test]
    fn rgba32f_whole_clear_skips_when_clean_and_reclears_when_dirty() {
        let (width, height) = (64u32, 48u32);
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        let clear = [0.25, -0.5, 1.5, 0.0];
        let bits = clear.map(f32::to_bits);
        target.clear_color_attachment(0, clear, [true; 4], None);
        assert!(target.clean.color0_all_clean_f32(width, height, bits));
        // Repeating the same whole clear keeps the clean state.
        target.clear_color_attachment(0, clear, [true; 4], None);
        assert!(target.clean.color0_all_clean_f32(width, height, bits));
        // A scissored clear drops the whole-plane clean value, so the next clear rewrites.
        target.clear_color_attachment(
            0,
            [9.0; 4],
            [true; 4],
            Some(Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            }),
        );
        assert!(!target.clean.color0_all_clean_f32(width, height, bits));
        target.clear_color_attachment(0, clear, [true; 4], None);
        let plane = target.colors[0].as_ref().unwrap();
        for idx in 0..(width * height) as usize {
            assert_bits(plane.read_rgba(idx), clear);
        }
        // A masked clear also drops the whole-plane clean value.
        target.clear_color_attachment(0, [1.0, 2.0, 3.0, 4.0], [false, true, false, true], None);
        assert!(!target.clean.color0_all_clean_f32(width, height, bits));
        target.clear_color_attachment(0, clear, [true; 4], None);
        // Draw-style invalidation makes the next clear rewrite the plane.
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        target.invalidate_all_clean();
        assert!(!target.clean.color0_all_clean_f32(width, height, [0; 4]));
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
        // A tile marked dirty must also force the next whole clear to rewrite.
        target.mark_color0_dirty(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        });
        assert!(!target.clean.color0_all_clean_f32(width, height, [0; 4]));
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
            buf.fill(7.0);
        }
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
        // force_opaque_alpha and force_opaque_alpha_rect both dirty the plane.
        target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
        target.force_opaque_alpha();
        assert_bits(
            target.colors[0].as_ref().unwrap().read_rgba(0),
            [0.25, 0.25, 0.25, 1.0],
        );
        target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
        assert_bits(
            target.colors[0].as_ref().unwrap().read_rgba(0),
            [0.25, 0.25, 0.25, 0.25],
        );
        target.force_opaque_alpha_rect(Rect {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
        });
        assert_bits(
            target.colors[0].as_ref().unwrap().read_rgba(0),
            [0.25, 0.25, 0.25, 1.0],
        );
        target.clear_color_attachment(0, [0.25, 0.25, 0.25, 0.25], [true; 4], None);
        assert_bits(
            target.colors[0].as_ref().unwrap().read_rgba(0),
            [0.25, 0.25, 0.25, 0.25],
        );
    }

    #[test]
    fn rgba32f_clear_after_blit_rewrites_dirty_plane() {
        let (width, height) = (8u32, 6u32);
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        let mut src =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        if let Some(ColorPlane::Rgba32F(buf)) = src.colors[0].as_mut() {
            buf.fill(1.0);
        }
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        target.blit_color_from(
            &src,
            0,
            0,
            [0, 0, width as i32, height as i32],
            [0, 0, width as i32, height as i32],
            false,
            None,
        );
        assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [1.0; 4]);
        target.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        assert_bits(target.colors[0].as_ref().unwrap().read_rgba(0), [0.0; 4]);
    }

    #[test]
    fn rgba8_whole_clear_reclears_when_dirty() {
        let mut target = RenderTarget::new(64, 48, false, false).unwrap();
        let color = [0.25, 0.5, 0.75, 1.0];
        target.clear_color_attachment(0, color, [true; 4], None);
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            px.bytes.fill(0);
        }
        target.mark_color0_dirty(Rect {
            x: 0,
            y: 0,
            w: 8,
            h: 8,
        });
        target.clear_color_attachment(0, color, [true; 4], None);
        let bytes = target.primary_rgba8().unwrap();
        for chunk in bytes.chunks_exact(4) {
            assert_eq!(chunk, &[64, 128, 191, 255]);
        }
    }

    fn seeded_rgba32f(width: u32, height: u32) -> RenderTarget {
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .unwrap();
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
            let special = [
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                -0.0,
                0.0,
                1.0,
                2.0,
                -1.0,
                0.5 / 255.0,
                1.5 / 255.0,
                254.5 / 255.0,
                1e30,
                -1e30,
                f32::MIN_POSITIVE,
            ];
            for (i, slot) in buf.iter_mut().enumerate() {
                let k = i as u32;
                *slot = if k % 7 == 0 {
                    special[(k as usize / 7) % special.len()]
                } else {
                    f32::from_bits(k.wrapping_mul(0x9E37_79B9).wrapping_add(0x1234_5678))
                };
            }
        }
        target
    }

    #[test]
    fn blit_rgba32f_to_rgba8_1to1_matches_reference_on_odd_widths() {
        for (sw, sh) in [
            (1u32, 1u32),
            (2, 1),
            (3, 2),
            (4, 3),
            (5, 2),
            (7, 3),
            (8, 4),
            (9, 2),
            (17, 3),
        ] {
            let src = seeded_rgba32f(sw, sh);
            let mut actual = RenderTarget::new(sw, sh, false, false).unwrap();
            let mut expected = RenderTarget::new(sw, sh, false, false).unwrap();
            for target in [&mut actual, &mut expected] {
                target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
            }
            let rect = [0, 0, sw as i32, sh as i32];
            blit_reference(&mut expected, &src, rect, rect, false, None);
            actual.blit_color_from(&src, 0, 0, rect, rect, false, None);
            assert_eq!(
                actual.primary_rgba8().unwrap(),
                expected.primary_rgba8().unwrap(),
                "size {sw}x{sh}"
            );
        }
    }

    #[test]
    fn blit_rgba32f_to_rgba8_rects_scissors_flips_and_linear_match_reference() {
        let cases = [
            (
                6u32,
                5u32,
                6u32,
                5u32,
                [1, 1, 4, 3],
                [0, 0, 4, 3],
                false,
                None,
            ),
            (6, 5, 6, 5, [1, 1, 4, 3], [2, 0, 4, 3], false, None),
            (
                6,
                5,
                6,
                5,
                [0, 0, 4, 3],
                [1, 1, 4, 3],
                false,
                Some(Rect {
                    x: 1,
                    y: 0,
                    w: 3,
                    h: 2,
                }),
            ),
            (4, 3, 4, 3, [0, 3, 4, -3], [0, 0, 4, 3], false, None),
            (4, 3, 4, 3, [0, 0, 4, 3], [0, 3, 4, -3], false, None),
            (4, 3, 4, 3, [0, 0, 4, 3], [0, 0, 4, 3], true, None),
            (4, 3, 4, 3, [0, 0, 8, 4], [0, 0, 4, 4], false, None),
        ];
        for (sw, sh, dw, dh, src_rect, dst_rect, linear, scissor) in cases {
            let src = seeded_rgba32f(sw, sh);
            let mut actual = RenderTarget::new(dw, dh, false, false).unwrap();
            let mut expected = RenderTarget::new(dw, dh, false, false).unwrap();
            for target in [&mut actual, &mut expected] {
                target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
            }
            blit_reference(&mut expected, &src, src_rect, dst_rect, linear, scissor);
            actual.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, scissor);
            assert_eq!(
                actual.primary_rgba8().unwrap(),
                expected.primary_rgba8().unwrap(),
                "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear} scissor {scissor:?}"
            );
        }
    }

    #[test]
    fn blit_rgba32f_to_rgba32f_1to1_preserves_bits() {
        let src = seeded_rgba32f(7, 5);
        let mut actual =
            RenderTarget::with_colors(7, 5, &[ColorFormat::Rgba32F], false, false).unwrap();
        let mut expected =
            RenderTarget::with_colors(7, 5, &[ColorFormat::Rgba32F], false, false).unwrap();
        for target in [&mut actual, &mut expected] {
            if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
                buf.fill(-9.0);
            }
        }
        blit_reference(&mut expected, &src, [1, 1, 5, 3], [0, 0, 5, 3], false, None);
        actual.blit_color_from(&src, 0, 0, [1, 1, 5, 3], [0, 0, 5, 3], false, None);
        for idx in 0..35usize {
            assert_bits(
                actual.colors[0].as_ref().unwrap().read_rgba(idx),
                expected.colors[0].as_ref().unwrap().read_rgba(idx),
            );
        }
    }

    #[test]
    fn blit_1to1_offset_subrects_match_reference() {
        let src = seeded_rgba8(6, 4);
        let mut actual = RenderTarget::new(6, 4, false, false).unwrap();
        let mut expected = RenderTarget::new(6, 4, false, false).unwrap();
        for target in [&mut actual, &mut expected] {
            target.clear_color_attachment(0, [0.5, 0.5, 0.5, 1.0], [true; 4], None);
        }
        // Source and destination sub-rects overlap in coordinate space.
        blit_reference(&mut expected, &src, [1, 0, 4, 3], [0, 1, 4, 3], false, None);
        actual.blit_color_from(&src, 0, 0, [1, 0, 4, 3], [0, 1, 4, 3], false, None);
        assert_eq!(
            actual.primary_rgba8().unwrap(),
            expected.primary_rgba8().unwrap()
        );
    }

    #[test]
    fn clear_stencil_masked_scissor_matches_reference() {
        let (width, height) = (4u32, 3u32);
        let scissor = Some(Rect {
            x: 1,
            y: 0,
            w: 2,
            h: 2,
        });
        let mut target = RenderTarget::new(width, height, false, true).unwrap();
        {
            let buf = target.stencil.as_mut().unwrap();
            for (i, s) in buf.iter_mut().enumerate() {
                *s = (i * 37) as u8;
            }
        }
        let mut expected = target.stencil.clone().unwrap();
        let rect = target.gl_scissor_to_topdown(scissor);
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                let idx = (y as u32 * width + x as u32) as usize;
                expected[idx] = (expected[idx] & !0x3C) | (0xA5 & 0x3C);
            }
        }
        target.clear_stencil(0xA5, 0x3C, scissor);
        assert_eq!(target.stencil.as_ref().unwrap(), &expected);
    }

    #[test]
    fn clear_depth_scissor_matches_reference() {
        let (width, height) = (5u32, 4u32);
        let mut target = RenderTarget::new(width, height, true, false).unwrap();
        let mut expected = target.depth.clone().unwrap();
        let rect = target.gl_scissor_to_topdown(Some(Rect {
            x: 2,
            y: 1,
            w: 2,
            h: 2,
        }));
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                expected[(y as u32 * width + x as u32) as usize] = 0.5;
            }
        }
        target.clear_depth(
            0.5,
            true,
            Some(Rect {
                x: 2,
                y: 1,
                w: 2,
                h: 2,
            }),
        );
        assert_eq!(target.depth.as_ref().unwrap(), &expected);
        // A cleared full target starts from ones, so an all-fill case is exact.
        target.clear_depth(0.0, true, None);
        target.materialize_depth();
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 0.0));
    }

    #[test]
    fn clear_stencil_full_mask_scissor_matches_reference() {
        let (width, height) = (5u32, 4u32);
        let mut target = RenderTarget::new(width, height, false, true).unwrap();
        target.stencil.as_mut().unwrap().fill(0xFF);
        let mut expected = target.stencil.clone().unwrap();
        let rect = target.gl_scissor_to_topdown(Some(Rect {
            x: 1,
            y: 0,
            w: 3,
            h: 2,
        }));
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                expected[(y as u32 * width + x as u32) as usize] = 0x0F;
            }
        }
        target.clear_stencil(
            0x0F,
            0xFF,
            Some(Rect {
                x: 1,
                y: 0,
                w: 3,
                h: 2,
            }),
        );
        assert_eq!(target.stencil.as_ref().unwrap(), &expected);
    }

    #[test]
    fn clear_depth_full_and_scissored() {
        let mut target = RenderTarget::new(3, 2, true, false).unwrap();
        target.clear_depth(2.0, true, None);
        target.materialize_depth();
        assert!(target.depth.as_ref().unwrap().iter().all(|d| *d == 1.0));
        // GL scissor y=1..2 is top-down row 0; columns 1..3.
        target.clear_depth(
            0.25,
            true,
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 1,
            }),
        );
        let depth = target.depth.as_ref().unwrap();
        assert_eq!(
            [depth[0], depth[1], depth[2], depth[3], depth[4]],
            [1.0, 0.25, 0.25, 1.0, 1.0]
        );
        target.clear_depth(0.0, false, None);
        assert_eq!(target.depth.as_ref().unwrap()[1], 0.25);
    }

    #[test]
    fn clear_stencil_full_and_partial_mask() {
        let mut target = RenderTarget::new(2, 2, false, true).unwrap();
        target.clear_stencil(0xAB, 0xFF, None);
        target.materialize_stencil();
        assert!(target.stencil.as_ref().unwrap().iter().all(|s| *s == 0xAB));
        // GL scissor y=0..1 is top-down row 1, column 0.
        target.clear_stencil(
            0x00,
            0x0F,
            Some(Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            }),
        );
        let stencil = target.stencil.as_ref().unwrap();
        assert_eq!(stencil[2], 0xA0);
        assert_eq!(stencil[0], 0xAB);
        assert_eq!(stencil[1], 0xAB);
        // A full write mask clears a scissored column outright.
        target.clear_stencil(
            0x0F,
            0xFF,
            Some(Rect {
                x: 1,
                y: 0,
                w: 1,
                h: 2,
            }),
        );
        let stencil = target.stencil.as_ref().unwrap();
        assert_eq!(
            [stencil[0], stencil[1], stencil[2], stencil[3]],
            [0xAB, 0x0F, 0xA0, 0x0F]
        );
        // A zero write mask is a no-op.
        target.clear_stencil(0xFF, 0x00, None);
        assert_eq!(target.stencil.as_ref().unwrap(), &[0xAB, 0x0F, 0xA0, 0x0F]);
    }

    #[test]
    fn blend_alpha_over() {
        let state = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let out = blend_rgba([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0], &state);
        assert_close(out, [0.5, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn blend_separate_rgb_and_alpha() {
        let state = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::Zero,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        };
        let out = blend_rgba([1.0, 0.5, 0.25, 1.0], [0.0, 0.0, 0.0, 0.25], &state);
        assert_close(out, [1.0, 0.5, 0.25, 0.25]);
    }

    #[test]
    fn blend_subtract_variants() {
        let subtract = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            eq_rgb: BlendEquation::Subtract,
            eq_alpha: BlendEquation::Subtract,
            ..BlendState::default()
        };
        assert_close(
            blend_rgba([1.0; 4], [0.25, 0.5, 0.75, 0.25], &subtract),
            [0.75, 0.5, 0.25, 0.75],
        );
        let reverse = BlendState {
            eq_rgb: BlendEquation::ReverseSubtract,
            eq_alpha: BlendEquation::ReverseSubtract,
            ..subtract
        };
        assert_close(
            blend_rgba([0.25, 0.5, 0.75, 0.25], [1.0; 4], &reverse),
            [0.75, 0.5, 0.25, 0.75],
        );
    }

    #[test]
    fn blend_min_max_ignore_factors() {
        let min = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::Zero,
            eq_rgb: BlendEquation::Min,
            eq_alpha: BlendEquation::Min,
            ..BlendState::default()
        };
        assert_close(
            blend_rgba([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3], &min),
            [0.2, 0.1, 0.4, 0.3],
        );
        let max = BlendState {
            eq_rgb: BlendEquation::Max,
            eq_alpha: BlendEquation::Max,
            ..min
        };
        assert_close(
            blend_rgba([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3], &max),
            [0.8, 0.9, 0.4, 0.6],
        );
    }

    #[test]
    fn blend_constant_color_and_saturate() {
        let constant = BlendState {
            enabled: true,
            src_rgb: BlendFactor::ConstantColor,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::ConstantAlpha,
            dst_alpha: BlendFactor::Zero,
            constant_color: [0.1, 0.2, 0.3, 0.4],
            ..BlendState::default()
        };
        assert_close(
            blend_rgba([1.0; 4], [0.0; 4], &constant),
            [0.1, 0.2, 0.3, 0.4],
        );
        let saturate = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlphaSaturate,
            dst_rgb: BlendFactor::Zero,
            ..BlendState::default()
        };
        assert_close(
            blend_rgba([1.0, 1.0, 1.0, 0.5], [0.0, 0.0, 0.0, 0.25], &saturate),
            [0.5, 0.5, 0.5, 0.5],
        );
    }

    #[test]
    fn blend_factor_covers_all_variants() {
        let src = [0.2, 0.4, 0.6, 0.5];
        let dst = [0.1, 0.3, 0.5, 0.25];
        let c = [0.7, 0.8, 0.9, 0.4];
        let f = |factor| blend_factor(factor, src, dst, c);
        assert_close(f(BlendFactor::Zero), [0.0; 4]);
        assert_close(f(BlendFactor::One), [1.0; 4]);
        assert_close(f(BlendFactor::SrcColor), src);
        assert_close(f(BlendFactor::OneMinusSrcColor), [0.8, 0.6, 0.4, 0.5]);
        assert_close(f(BlendFactor::DstColor), dst);
        assert_close(f(BlendFactor::OneMinusDstColor), [0.9, 0.7, 0.5, 0.75]);
        assert_close(f(BlendFactor::SrcAlpha), [0.5; 4]);
        assert_close(f(BlendFactor::OneMinusSrcAlpha), [0.5; 4]);
        assert_close(f(BlendFactor::DstAlpha), [0.25; 4]);
        assert_close(f(BlendFactor::OneMinusDstAlpha), [0.75; 4]);
        assert_close(f(BlendFactor::ConstantColor), c);
        assert_close(f(BlendFactor::OneMinusConstantColor), [0.3, 0.2, 0.1, 0.6]);
        assert_close(f(BlendFactor::ConstantAlpha), [0.4; 4]);
        assert_close(f(BlendFactor::OneMinusConstantAlpha), [0.6; 4]);
        assert_close(f(BlendFactor::SrcAlphaSaturate), [0.5, 0.5, 0.5, 1.0]);
    }

    #[test]
    fn blend_disabled_returns_source() {
        let state = BlendState {
            enabled: false,
            ..BlendState::default()
        };
        assert_close(
            blend_rgba([0.1, 0.2, 0.3, 0.4], [0.9; 4], &state),
            [0.1, 0.2, 0.3, 0.4],
        );
    }

    #[test]
    fn blend_fast_paths_match_general_path() {
        let samples = [
            ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
            ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
            ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
            ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
        ];
        let standard = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let premultiplied = BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        for (src, dst) in samples {
            assert_bits(
                blend_rgba(src, dst, &standard),
                general_blend(src, dst, &standard),
            );
            assert_bits(
                blend_rgba(src, dst, &premultiplied),
                general_blend(src, dst, &premultiplied),
            );
        }
    }

    #[test]
    fn blend_fast_paths_require_matching_alpha_factors() {
        // RGB matches the standard fast path but alpha does not, so the general path runs.
        let mixed = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::Zero,
            ..BlendState::default()
        };
        let src = [1.0, 0.0, 0.0, 0.5];
        let dst = [0.0, 0.0, 1.0, 1.0];
        assert_bits(
            blend_rgba(src, dst, &mixed),
            general_blend(src, dst, &mixed),
        );
        // The alpha lane differs from the fast-path formula, proving the guard is load-bearing.
        let fast = BlendState {
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..mixed
        };
        assert_ne!(
            blend_rgba(src, dst, &mixed)[3].to_bits(),
            blend_rgba(src, dst, &fast)[3].to_bits()
        );
    }

    #[test]
    fn blend_non_add_equations_bypass_fast_paths() {
        let src = [0.2, 0.9, 0.4, 0.6];
        let dst = [0.8, 0.1, 0.4, 0.3];
        let base = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        for eq in [
            BlendEquation::Subtract,
            BlendEquation::Min,
            BlendEquation::Max,
        ] {
            let state = BlendState {
                eq_rgb: eq,
                eq_alpha: eq,
                ..base
            };
            assert_bits(
                blend_rgba(src, dst, &state),
                general_blend(src, dst, &state),
            );
        }
        let constant = BlendState {
            src_rgb: BlendFactor::ConstantColor,
            dst_rgb: BlendFactor::ConstantColor,
            constant_color: [0.1, 0.2, 0.3, 0.4],
            ..base
        };
        assert_bits(
            blend_rgba(src, dst, &constant),
            general_blend(src, dst, &constant),
        );
    }

    #[test]
    fn blend_additive_and_multiply_fast_paths_match_general_path() {
        let samples = [
            ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
            ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
            ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
            ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
            // Signed zero and negative lanes pin the exact-bit contract.
            ([-0.5, 0.0, -0.0, 0.25], [-0.0, -1.0, 0.5, -0.0]),
        ];
        let states = [
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::One,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcAlpha,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::SrcAlpha,
                dst_alpha: BlendFactor::One,
                ..BlendState::default()
            },
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::DstColor,
                dst_rgb: BlendFactor::Zero,
                src_alpha: BlendFactor::DstColor,
                dst_alpha: BlendFactor::Zero,
                ..BlendState::default()
            },
            // RGB alone matches additive; the alpha factors force the general path.
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::One,
                dst_rgb: BlendFactor::One,
                src_alpha: BlendFactor::SrcAlpha,
                dst_alpha: BlendFactor::OneMinusSrcAlpha,
                ..BlendState::default()
            },
        ];
        for state in states {
            for (src, dst) in samples {
                assert_bits(
                    blend_rgba(src, dst, &state),
                    general_blend(src, dst, &state),
                );
            }
        }
    }

    #[test]
    fn blend_separate_alpha_fast_paths_match_general_path() {
        let samples = [
            ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
            ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
            ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
            ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
            // Signed zero and an out-of-range alpha pin the exact-bit contract.
            ([-0.5, 0.0, -0.0, -0.0], [-0.0, -1.0, 0.5, 1.0]),
            ([1.6, -0.4, 0.5, 1.3], [0.2, 0.3, 0.4, 0.0]),
        ];
        let states = [
            // RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ZERO`/`ONE`.
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcAlpha,
                dst_rgb: BlendFactor::OneMinusSrcAlpha,
                src_alpha: BlendFactor::Zero,
                dst_alpha: BlendFactor::One,
                ..BlendState::default()
            },
            // RGB Add with alpha `ONE`/`ONE_MINUS_SRC_ALPHA` and `ReverseSubtract`.
            BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcAlpha,
                dst_rgb: BlendFactor::OneMinusSrcAlpha,
                src_alpha: BlendFactor::One,
                dst_alpha: BlendFactor::OneMinusSrcAlpha,
                eq_rgb: BlendEquation::Add,
                eq_alpha: BlendEquation::ReverseSubtract,
                ..BlendState::default()
            },
        ];
        for state in states {
            for (src, dst) in samples {
                assert_bits(
                    blend_rgba(src, dst, &state),
                    general_blend(src, dst, &state),
                );
            }
        }
    }

    #[test]
    fn blend_min_max_fast_paths_match_general_path() {
        let samples = [
            ([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3]),
            ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
            ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
            // Signed zero pins the component-wise bit contract against the general path.
            ([-0.0, 0.0, -0.5, 1.5], [0.0, -0.0, 0.5, -1.0]),
        ];
        for eq in [BlendEquation::Min, BlendEquation::Max] {
            // Factors are deliberately arbitrary: MIN/MAX must ignore them.
            let state = BlendState {
                enabled: true,
                src_rgb: BlendFactor::SrcAlpha,
                dst_rgb: BlendFactor::OneMinusDstColor,
                src_alpha: BlendFactor::ConstantAlpha,
                dst_alpha: BlendFactor::SrcAlphaSaturate,
                eq_rgb: eq,
                eq_alpha: eq,
                constant_color: [0.3, 0.6, 0.9, 0.4],
            };
            for (src, dst) in samples {
                assert_bits(
                    blend_rgba(src, dst, &state),
                    general_blend(src, dst, &state),
                );
            }
        }
    }

    #[test]
    fn compare_func_tests() {
        assert!(CompareFunc::Less.test_f32(0.25, 0.5));
        assert!(!CompareFunc::Less.test_f32(0.5, 0.25));
        assert!(CompareFunc::Lequal.test_f32(0.5, 0.5));
        assert!(CompareFunc::Gequal.test_f32(0.5, 0.5));
        assert!(CompareFunc::Notequal.test_u8(3, 4));
        assert!(!CompareFunc::Never.test_u8(0, 0));
        assert!(CompareFunc::Always.test_u8(0, 255));
        assert!(CompareFunc::Equal.test_u8(7, 7));
        assert!(CompareFunc::Greater.test_u8(8, 7));
    }

    #[test]
    fn stencil_ops_apply() {
        assert_eq!(StencilOp::Keep.apply(7, 42), 7);
        assert_eq!(StencilOp::Zero.apply(7, 42), 0);
        assert_eq!(StencilOp::Replace.apply(7, 42), 42);
        assert_eq!(StencilOp::Incr.apply(10, 0), 11);
        assert_eq!(StencilOp::Incr.apply(255, 0), 255);
        assert_eq!(StencilOp::IncrWrap.apply(255, 0), 0);
        assert_eq!(StencilOp::IncrWrap.apply(10, 0), 11);
        assert_eq!(StencilOp::Decr.apply(10, 0), 9);
        assert_eq!(StencilOp::Decr.apply(0, 0), 0);
        assert_eq!(StencilOp::DecrWrap.apply(0, 0), 255);
        assert_eq!(StencilOp::DecrWrap.apply(10, 0), 9);
        assert_eq!(StencilOp::Invert.apply(0b1010_1010, 0), 0b0101_0101);
    }

    #[test]
    fn stencil_write_mask_preserves_bits() {
        assert_eq!(
            stencil_write(0b1111_0000, 0b0000_1111, 0b0000_1111),
            0b1111_1111
        );
        assert_eq!(stencil_write(0xAA, 0x55, 0x0F), 0xA5);
        assert_eq!(stencil_write(0xAA, 0x55, 0x00), 0xAA);
    }

    #[test]
    fn stencil_test_uses_ref_and_read_mask() {
        let face = StencilFace {
            func: CompareFunc::Less,
            ref_val: 5,
            ..StencilFace::default()
        };
        assert!(stencil_test(&face, 10));
        assert!(!stencil_test(&face, 3));
        let masked = StencilFace {
            func: CompareFunc::Less,
            ref_val: 0x10,
            read_mask: 0x0F,
            ..StencilFace::default()
        };
        assert!(stencil_test(&masked, 0x1F));
        assert!(!stencil_test(&masked, 0x20));
    }

    #[test]
    fn read_pixels_is_bottom_up_with_zero_padding() {
        let mut target = RenderTarget::new(2, 2, false, false).unwrap();
        fill(
            target.colors[0].as_mut().unwrap(),
            &[
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ],
        );
        let pixels = target.read_pixels_rgba8(0, 0, 0, 2, 2);
        assert_eq!(
            pixels,
            vec![
                0u8, 0, 255, 255, 255, 255, 255, 255, // bottom: blue, white
                255, 0, 0, 255, 0, 255, 0, 255, // top: red, green
            ]
        );
        let padded = target.read_pixels_rgba8(0, -1, -1, 2, 2);
        assert_eq!(
            padded,
            vec![
                0u8, 0, 0, 0, 0, 0, 0, 0, // GL row -1 is out of bounds
                0, 0, 0, 0, 0, 0, 255, 255, // GL row 0, x -1 zero, x 0 blue
            ]
        );
    }

    #[test]
    fn read_pixels_rgba8_plane_copy_matches_reference() {
        let mut target = RenderTarget::new(4, 3, false, false).unwrap();
        {
            let plane = target.colors[0].as_mut().unwrap();
            for idx in 0..12 {
                let v = (idx % 5) as f32 / 5.0;
                plane.write_rgba(idx, [v, 0.2, 0.4, 1.0], [true; 4]);
            }
        }
        let (gl_x, gl_y, w, h) = (-1, 0, 3, 2);
        let actual = target.read_pixels_rgba8(0, gl_x, gl_y, w, h);
        // Reference is the old per-pixel read/convert path the bulk copy replaces.
        let mut expected = vec![0u8; (w * h * 4) as usize];
        let plane = target.colors[0].as_ref().unwrap();
        for row in 0..h {
            let ty = 3 - 1 - (gl_y + row);
            if !(0..3).contains(&ty) {
                continue;
            }
            for col in 0..w {
                let tx = gl_x + col;
                if !(0..4).contains(&tx) {
                    continue;
                }
                let rgba = plane.read_rgba((ty * 4 + tx) as usize);
                let base = ((row * w + col) * 4) as usize;
                for ch in 0..4 {
                    expected[base + ch] = to_u8(rgba[ch]);
                }
            }
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn read_pixels_rgba32f_converts_with_zero_padding() {
        let mut target = RenderTarget::new(3, 2, false, false).unwrap();
        target.colors[0] = Some(ColorPlane::new_rgba32f(3, 2));
        {
            let plane = target.colors[0].as_mut().unwrap();
            for idx in 0..6 {
                let v = idx as f32 / 5.0;
                plane.write_rgba(idx, [v, 0.5, 2.0, -1.0], [true; 4]);
            }
        }
        let (gl_x, gl_y, w, h) = (-1, 0, 3, 2);
        let actual = target.read_pixels_rgba8(0, gl_x, gl_y, w, h);
        let mut expected = vec![0u8; (w * h * 4) as usize];
        let plane = target.colors[0].as_ref().unwrap();
        for row in 0..h {
            let ty = 2 - 1 - (gl_y + row);
            for col in 0..w {
                let tx = gl_x + col;
                if !(0..3).contains(&tx) {
                    continue;
                }
                let rgba = plane.read_rgba((ty * 3 + tx) as usize);
                let base = ((row * w + col) * 4) as usize;
                for ch in 0..4 {
                    expected[base + ch] = to_u8(rgba[ch]);
                }
            }
        }
        assert_eq!(actual, expected);
        // A rect fully outside the target still returns a zeroed buffer.
        assert_eq!(target.read_pixels_rgba8(0, 5, 5, 2, 2), vec![0u8; 16]);
        assert_eq!(target.read_pixels_rgba8(0, -4, -4, 2, 2), vec![0u8; 16]);
    }

    #[test]
    fn blit_nearest_copies_pixels() {
        let mut src = RenderTarget::new(2, 2, false, false).unwrap();
        fill(
            src.colors[0].as_mut().unwrap(),
            &[
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ],
        );
        let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
        dst.blit_color_from(&src, 0, 0, [0, 0, 2, 2], [0, 0, 2, 2], false, None);
        assert_eq!(dst.primary_rgba8().unwrap(), src.primary_rgba8().unwrap());
    }

    #[test]
    fn blit_linear_blends_between_texels() {
        let mut src = RenderTarget::new(1, 2, false, false).unwrap();
        fill(
            src.colors[0].as_mut().unwrap(),
            &[[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]],
        );
        let mut dst = RenderTarget::new(1, 1, false, false).unwrap();
        dst.blit_color_from(&src, 0, 0, [0, 0, 1, 2], [0, 0, 1, 1], true, None);
        assert_eq!(dst.primary_rgba8().unwrap(), &[128, 128, 128, 255][..]);
    }

    #[test]
    fn blit_flips_when_source_rect_is_reversed() {
        let mut src = RenderTarget::new(2, 2, false, false).unwrap();
        fill(
            src.colors[0].as_mut().unwrap(),
            &[
                [1.0, 0.0, 0.0, 1.0],
                [0.0, 1.0, 0.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ],
        );
        let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
        dst.blit_color_from(&src, 0, 0, [0, 2, 2, -2], [0, 0, 2, 2], false, None);
        let bytes = dst.primary_rgba8().unwrap();
        let pixel = |x: usize, y: usize| {
            let b = (y * 2 + x) * 4;
            [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
        };
        assert_eq!(pixel(0, 0), [0, 0, 255, 255]);
        assert_eq!(pixel(1, 0), [255, 255, 255, 255]);
        assert_eq!(pixel(0, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(1, 1), [0, 255, 0, 255]);
    }

    #[test]
    fn blit_respects_scissor() {
        let mut src = RenderTarget::new(2, 2, false, false).unwrap();
        fill(src.colors[0].as_mut().unwrap(), &[[1.0; 4]; 4]);
        let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
        dst.blit_color_from(
            &src,
            0,
            0,
            [0, 0, 2, 2],
            [0, 0, 2, 2],
            false,
            Some(Rect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
            }),
        );
        let bytes = dst.primary_rgba8().unwrap();
        let pixel = |x: usize, y: usize| {
            let b = (y * 2 + x) * 4;
            [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
        };
        assert_eq!(pixel(0, 1), [255, 255, 255, 255]);
        assert_eq!(pixel(1, 1), [0, 0, 0, 0]);
        assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn with_colors_builds_mrt_planes_with_exact_formats() {
        let target = RenderTarget::with_colors(
            2,
            2,
            &[ColorFormat::Rgba8, ColorFormat::Rgba32F],
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            target.colors[0].as_ref().unwrap().format(),
            ColorFormat::Rgba8
        );
        assert_eq!(
            target.colors[1].as_ref().unwrap().format(),
            ColorFormat::Rgba32F
        );
        assert!(target.colors[2].is_none());
        assert_eq!(target.byte_size(), 2 * 2 * 4 + 2 * 2 * 16 + 2 * 2 * 4);
        assert!(RenderTarget::with_colors(1, 1, &[ColorFormat::Rgba8; 5], false, false).is_err());
        // A depth-only FBO allocates no color planes.
        let depth_only = RenderTarget::with_colors(1, 1, &[], true, false).unwrap();
        assert!(depth_only.colors.iter().all(Option::is_none));
        assert!(depth_only.depth.is_some());
    }

    #[test]
    fn clear_color_clears_every_allocated_plane() {
        let mut target = RenderTarget::with_colors(
            1,
            1,
            &[ColorFormat::Rgba8, ColorFormat::Rgba32F],
            false,
            false,
        )
        .unwrap();
        target.clear_color([0.25, 0.5, 0.75, 1.0], [true; 4], None);
        assert_eq!(
            target.read_pixels_rgba8(0, 0, 0, 1, 1),
            vec![64, 128, 191, 255]
        );
        assert_eq!(
            target.colors[1].as_ref().unwrap().read_rgba(0),
            [0.25, 0.5, 0.75, 1.0]
        );
    }

    #[test]
    fn read_pixels_alignment_pads_rows() {
        let mut target = RenderTarget::new(1, 2, false, false).unwrap();
        target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true; 4], None);
        let tight = target.read_pixels_rgba8_aligned(0, 0, 0, 1, 2, 4);
        assert_eq!(tight.len(), 8);
        let padded = target.read_pixels_rgba8_aligned(0, 0, 0, 1, 2, 8);
        assert_eq!(padded.len(), 16);
        assert_eq!(&padded[..4], &tight[..4]);
        assert_eq!(&padded[8..12], &tight[4..8]);
        assert_eq!(&padded[4..8], &[0, 0, 0, 0]);
    }

    #[test]
    fn read_pixels_rgba32f_preserves_hdr() {
        let mut target =
            RenderTarget::with_colors(2, 1, &[ColorFormat::Rgba32F], false, false).unwrap();
        {
            let plane = target.colors[0].as_mut().unwrap();
            plane.write_rgba(0, [2.0, -1.0, 0.5, 4.0], [true; 4]);
            plane.write_rgba(1, [0.25; 4], [true; 4]);
        }
        let floats = target.read_pixels_rgba32f(0, 0, 0, 2, 1, 4);
        assert_eq!(floats, vec![2.0, -1.0, 0.5, 4.0, 0.25, 0.25, 0.25, 0.25]);
        // The RGBA8 path clamps the same values to 8-bit.
        assert_eq!(
            target.read_pixels_rgba8(0, 0, 0, 2, 1),
            vec![255, 0, 128, 255, 64, 64, 64, 64]
        );
    }

    #[test]
    fn gl_enum_round_trips() {
        assert_eq!(BlendFactor::from_gl(0x0302), Some(BlendFactor::SrcAlpha));
        assert_eq!(
            BlendFactor::from_gl(0x8004),
            Some(BlendFactor::OneMinusConstantAlpha)
        );
        assert_eq!(BlendFactor::from_gl(0x1234), None);
        assert_eq!(
            BlendEquation::from_gl(0x800B),
            Some(BlendEquation::ReverseSubtract)
        );
        assert_eq!(BlendEquation::from_gl(0x1234), None);
        assert_eq!(CompareFunc::from_gl(0x0203), Some(CompareFunc::Lequal));
        assert_eq!(CompareFunc::from_gl(0x1234), None);
        assert_eq!(StencilOp::from_gl(0x8508), Some(StencilOp::DecrWrap));
        assert_eq!(StencilOp::from_gl(0x1234), None);
    }

    fn solid_rgba8(width: u32, height: u32, px: [u8; 4]) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, false, false).expect("target");
        if let Some(ColorPlane::Rgba8(bytes)) = target.colors[0].as_mut() {
            for chunk in bytes.chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
        // The direct byte write bypasses `write_rgba`, so drop the fresh clean bits too.
        target.mark_color0_dirty(Rect {
            x: 0,
            y: 0,
            w: width as i32,
            h: height as i32,
        });
        target
    }

    #[test]
    fn blit_source_rect_past_plane_is_clipped_without_panicking() {
        let src = solid_rgba8(4, 4, [10, 20, 30, 255]);
        let mut dst = solid_rgba8(4, 4, [0, 0, 0, 255]);
        // An 8-wide source rect over a 4-wide plane used to index past the plane.
        dst.blit_color_from(&src, 0, 0, [0, 0, 8, 4], [0, 0, 4, 4], false, None);
        let out = dst.primary_rgba8().expect("rgba8 plane");
        assert_eq!(&out[0..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn blit_in_bounds_1to1_still_uses_the_row_copy() {
        let src = solid_rgba8(4, 4, [1, 2, 3, 4]);
        let mut dst = solid_rgba8(4, 4, [0, 0, 0, 0]);
        dst.blit_color_from(&src, 0, 0, [0, 0, 4, 4], [0, 0, 4, 4], false, None);
        let out = dst.primary_rgba8().expect("rgba8 plane");
        assert_eq!(&out[0..4], &[1, 2, 3, 4]);
        assert_eq!(&out[out.len() - 4..], &[1, 2, 3, 4]);
    }

    #[test]
    fn snapshot_rect_clamps_to_the_source_plane() {
        let src = solid_rgba8(1, 1, [7, 8, 9, 255]);
        // A 4096x4096 request against a 1x1 plane must allocate one texel, not 67 MiB.
        assert_eq!(src.snapshot_byte_size(0, [0, 0, 4096, 4096]), Some(4));
        let (temp, _) = src.snapshot_rect(0, [0, 0, 4096, 4096]).expect("snapshot");
        assert_eq!((temp.width, temp.height), (1, 1));
    }

    fn srgb_target(width: u32, height: u32) -> RenderTarget {
        RenderTarget::with_colors(width, height, &[ColorFormat::Srgb8Alpha8], false, false)
            .expect("srgb target")
    }

    fn srgb_bytes(target: &RenderTarget) -> &[u8] {
        match target.colors[0].as_ref().expect("plane") {
            ColorPlane::Rgba8(px) => px.as_bytes(),
            ColorPlane::Rgba32F(_) => panic!("expected an 8-bit plane"),
        }
    }

    #[test]
    fn srgb_plane_encodes_on_write_and_decodes_on_read() {
        let mut target = srgb_target(1, 1);
        assert_eq!(
            target.colors[0].as_ref().unwrap().format(),
            ColorFormat::Srgb8Alpha8
        );
        assert_eq!(target.colors[0].as_ref().unwrap().byte_size(), 4);
        target.colors[0].as_mut().unwrap().write_rgba(
            0,
            [0.21586, 0.21586, 0.21586, 1.0],
            [true; 4],
        );
        assert_eq!(srgb_bytes(&target), &[128, 128, 128, 255]);
        // Reading decodes back to linear light, within one byte's worth of error.
        let back = target.colors[0].as_ref().unwrap().read_rgba(0);
        assert!((back[0] - 0.21586).abs() < 1e-3, "{:?}", back);
        assert!(
            (back[3] - 1.0).abs() < 1e-6,
            "alpha stays linear: {:?}",
            back
        );

        // A clear encodes too, and the primary bytes stay readable for uploads.
        target.clear_color_attachment(0, [0.21586, 0.21586, 0.21586, 1.0], [true; 4], None);
        assert_eq!(target.primary_rgba8(), Some(&[128u8, 128, 128, 255][..]));
    }

    #[test]
    fn srgb_plane_blends_in_linear_space() {
        let mut target = srgb_target(1, 1);
        // Store an encoded mid-dark byte, then blend a linear 0.5 over it.
        target.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(0, [0.05127; 4], [true; 4]);
        assert_eq!(srgb_bytes(&target)[0], 64);
        let state = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let plane = target.colors[0].as_mut().unwrap();
        let dst = plane.read_rgba(0);
        let out = blend_rgba([0.5, 0.5, 0.5, 0.5], dst, &state);
        plane.write_rgba(0, out, [true; 4]);
        // 0.5 * 0.5 + 0.5 * 0.05127 = 0.2756 linear, which encodes to 143.
        assert_eq!(srgb_bytes(&target)[0], 143);
        // Negative control: blending the encoded bytes would land near 96 instead.
        assert_ne!(srgb_bytes(&target)[0], 96);
    }

    #[test]
    fn srgb_blit_converts_between_encodings() {
        let mut linear = solid_rgba8(1, 1, [55, 55, 55, 255]);
        let mut srgb = srgb_target(1, 1);
        srgb.blit_color_from(&linear, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
        assert_eq!(srgb_bytes(&srgb), &[128, 128, 128, 255]);
        // The reverse direction decodes back to the linear byte.
        let mut back = RenderTarget::new(1, 1, false, false).expect("target");
        back.blit_color_from(&srgb, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
        assert_eq!(back.primary_rgba8(), Some(&[55u8, 55, 55, 255][..]));
        // A same-encoding copy keeps the exact bytes and takes the 1:1 row path.
        let mut srgb_copy = srgb_target(1, 1);
        srgb_copy.blit_color_from(&srgb, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
        assert_eq!(srgb_bytes(&srgb_copy), srgb_bytes(&srgb));
        linear.clear_color_attachment(0, [0.0; 4], [true; 4], None);
        assert_eq!(linear.primary_rgba8(), Some(&[0u8; 4][..]));
    }

    #[test]
    fn srgb_resize_and_snapshot_keep_the_encoding() {
        let mut target = srgb_target(2, 1);
        target.resize(4, 2).expect("resize");
        assert_eq!(
            target.colors[0].as_ref().unwrap().format(),
            ColorFormat::Srgb8Alpha8
        );
        assert_eq!(target.colors[0].as_ref().unwrap().byte_size(), 4 * 2 * 4);
        let (snapshot, _) = target.snapshot_rect(0, [0, 0, 2, 1]).expect("snapshot");
        assert_eq!(
            snapshot.colors[0].as_ref().unwrap().format(),
            ColorFormat::Srgb8Alpha8
        );
        assert_eq!(snapshot.colors[0].as_ref().unwrap().byte_size(), 2 * 4);
    }

    /// Depth and stencil planes seeded so every texel is `row * width + column`, top-down.
    fn seeded_depth(width: u32, height: u32) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, true, true).expect("target");
        if let Some(depth) = target.depth.as_mut() {
            for (idx, d) in depth.iter_mut().enumerate() {
                *d = idx as f32;
            }
        }
        if let Some(stencil) = target.stencil.as_mut() {
            for (idx, s) in stencil.iter_mut().enumerate() {
                *s = idx as u8;
            }
        }
        target
    }

    /// Depth/stencil planes pre-filled with a sentinel, so untouched texels are unambiguous.
    fn sentinel_depth(width: u32, height: u32) -> RenderTarget {
        let mut target = RenderTarget::new(width, height, true, true).expect("target");
        if let Some(depth) = target.depth.as_mut() {
            depth.fill(99.0);
        }
        if let Some(stencil) = target.stencil.as_mut() {
            stencil.fill(99);
        }
        target
    }

    #[test]
    fn blit_depth_scales_nearest_neighbour() {
        let src = seeded_depth(4, 4);
        let mut dst = sentinel_depth(2, 2);
        dst.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 2, 2], None);
        assert_eq!(dst.depth.as_ref().unwrap(), &[5.0, 7.0, 13.0, 15.0]);
        // A depthless target is left alone rather than trapping.
        let mut plain = RenderTarget::new(2, 2, false, false).expect("target");
        plain.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 2, 2], None);
        assert!(plain.depth.is_none());
    }

    #[test]
    fn blit_depth_flips_when_the_source_rect_is_reversed() {
        let src = seeded_depth(4, 4);
        let mut dst = sentinel_depth(4, 4);
        dst.blit_depth_from(&src, [0, 4, 4, -4], [0, 0, 4, 4], None);
        assert_eq!(
            dst.depth.as_ref().unwrap(),
            &[
                12.0, 13.0, 14.0, 15.0, 8.0, 9.0, 10.0, 11.0, 4.0, 5.0, 6.0, 7.0, 0.0, 1.0, 2.0,
                3.0
            ]
        );
    }

    #[test]
    fn blit_depth_clamps_oob_rects_and_scissor() {
        let src = seeded_depth(4, 4);
        // A destination rect that starts past the left edge only writes its visible half.
        let mut dst = sentinel_depth(4, 4);
        dst.blit_depth_from(&src, [0, 0, 4, 4], [2, 0, 4, 4], None);
        let depth = dst.depth.as_ref().unwrap();
        assert_eq!(
            [depth[0], depth[1], depth[2], depth[3]],
            [99.0, 99.0, 0.0, 1.0]
        );
        assert_eq!(
            [depth[12], depth[13], depth[14], depth[15]],
            [99.0, 99.0, 12.0, 13.0]
        );

        // A source rect past the plane clamps to its edge texels instead of reading OOB.
        let mut clamped = sentinel_depth(4, 4);
        clamped.blit_depth_from(&src, [0, 0, 8, 8], [0, 0, 4, 4], None);
        let depth = clamped.depth.as_ref().unwrap();
        assert_eq!(
            [depth[0], depth[3], depth[12], depth[15]],
            [1.0, 3.0, 13.0, 15.0]
        );

        // A GL scissor keeps the top-down rows 2..4 and columns 0..2 only.
        let mut scissored = sentinel_depth(4, 4);
        scissored.blit_depth_from(
            &src,
            [0, 0, 4, 4],
            [0, 0, 4, 4],
            Some(Rect {
                x: 0,
                y: 0,
                w: 2,
                h: 2,
            }),
        );
        let depth = scissored.depth.as_ref().unwrap();
        assert_eq!([depth[0], depth[1], depth[2], depth[3]], [99.0; 4]);
        assert_eq!(
            [depth[8], depth[9], depth[10], depth[11]],
            [8.0, 9.0, 99.0, 99.0]
        );
        assert_eq!(
            [depth[12], depth[13], depth[14], depth[15]],
            [12.0, 13.0, 99.0, 99.0]
        );

        // Degenerate rects and empty scissors are no-ops.
        let mut empty = sentinel_depth(4, 4);
        empty.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 0, 4], None);
        empty.blit_depth_from(&src, [0, 0, 0, 0], [0, 0, 4, 4], None);
        empty.blit_depth_from(
            &src,
            [0, 0, 4, 4],
            [0, 0, 4, 4],
            Some(Rect {
                x: 9,
                y: 9,
                w: 1,
                h: 1,
            }),
        );
        assert!(empty.depth.as_ref().unwrap().iter().all(|d| *d == 99.0));
    }

    #[test]
    fn blit_stencil_copies_and_flips() {
        let src = seeded_depth(4, 4);
        let mut dst = sentinel_depth(4, 4);
        dst.blit_stencil_from(&src, [0, 0, 4, 4], [0, 0, 4, 4], None);
        assert_eq!(dst.stencil.as_ref().unwrap(), src.stencil.as_ref().unwrap());

        let mut flipped = sentinel_depth(4, 4);
        flipped.blit_stencil_from(&src, [0, 4, 4, -4], [0, 0, 4, 4], None);
        assert_eq!(
            flipped.stencil.as_ref().unwrap(),
            &[12u8, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3]
        );

        // A stencilless target ignores the blit entirely.
        let mut plain = RenderTarget::new(4, 4, false, false).expect("target");
        plain.blit_stencil_from(&src, [0, 0, 4, 4], [0, 0, 4, 4], None);
        assert!(plain.stencil.is_none());
    }

    fn float_target(colors: &[[f32; 4]]) -> RenderTarget {
        let formats = [ColorFormat::Rgba32F];
        let mut target = RenderTarget::with_colors(colors.len() as u32, 1, &formats, false, false)
            .expect("float target");
        for (idx, color) in colors.iter().enumerate() {
            target.colors[0]
                .as_mut()
                .unwrap()
                .write_rgba(idx, *color, [true; 4]);
        }
        target
    }

    fn f32s(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn read_pixels_typed_keeps_exact_float_rgba() {
        let target = float_target(&[[2.0, -1.0, 0.5, 4.0], [0.25, 0.25, 0.25, 0.25]]);
        let bytes = target
            .read_pixels_typed(0, 0, 0, 2, 1, GL_RGBA, GL_FLOAT, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(bytes.len(), 32);
        assert_eq!(
            f32s(&bytes),
            vec![2.0, -1.0, 0.5, 4.0, 0.25, 0.25, 0.25, 0.25]
        );

        // `RED` takes channel 0 only, and keeps HDR values intact.
        let red = target
            .read_pixels_typed(0, 0, 0, 2, 1, GL_RED, GL_FLOAT, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(f32s(&red), vec![2.0, 0.25]);

        // `RG` takes the first two channels.
        let rg = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RG, GL_FLOAT, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(f32s(&rg), vec![2.0, -1.0]);
    }

    #[test]
    fn read_pixels_typed_writes_half_float() {
        let target = float_target(&[[1.0, 0.5, 2.0, -1.0]]);
        let bytes = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_HALF_FLOAT, 4, 0, 0, 0)
            .expect("readback");
        let halves: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(halves, vec![0x3C00, 0x3800, 0x4000, 0xBC00]);
        // The WebGL 1 spelling of the same type is accepted.
        let oes = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_HALF_FLOAT_OES, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(oes, bytes);
    }

    #[test]
    fn read_pixels_typed_tight_rgba8_reads_bottom_up() {
        let mut target = RenderTarget::new(2, 2, false, false).expect("target");
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            px.bytes
                .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        }
        let bytes = target
            .read_pixels_typed(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(
            bytes,
            vec![9, 10, 11, 12, 13, 14, 15, 16, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn read_pixels_typed_honors_pack_row_length_and_skips() {
        let mut target = RenderTarget::new(2, 2, false, false).expect("target");
        let pixels = [
            [1u8, 2, 3, 4],
            [5, 6, 7, 8],
            [9, 10, 11, 12],
            [13, 14, 15, 16],
        ];
        for (idx, px) in pixels.iter().enumerate() {
            let rgba = px.map(|b| b as f32 / 255.0);
            target.colors[0]
                .as_mut()
                .unwrap()
                .write_rgba(idx, rgba, [true; 4]);
        }
        // Two rows of two pixels, one row skipped, one pixel skipped, four texels per row.
        let bytes = target
            .read_pixels_typed(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 4, 1, 1)
            .expect("readback");
        assert_eq!(bytes.len(), 3 * 16);
        assert_eq!(&bytes[..16], &[0u8; 16]);
        // GL row 0 is the bottom plane row, which starts at top-down row 1.
        assert_eq!(&bytes[16..20], &[0; 4]);
        assert_eq!(&bytes[20..24], &[9, 10, 11, 12]);
        assert_eq!(&bytes[24..28], &[13, 14, 15, 16]);
        assert_eq!(&bytes[28..36], &[0u8; 8]);
        assert_eq!(&bytes[36..40], &[1, 2, 3, 4]);
        assert_eq!(&bytes[40..44], &[5, 6, 7, 8]);
        assert_eq!(&bytes[44..48], &[0u8; 4]);
        // Out-of-range columns and rows stay zero instead of trapping.
        let clipped = target
            .read_pixels_typed(0, -1, -1, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(clipped.len(), 16);
        assert_eq!(&clipped[..12], &[0u8; 12]);
    }

    #[test]
    fn read_pixels_typed_rgba8_row_copy_preserves_pack_layout() {
        let mut target = RenderTarget::new(4, 4, false, false).expect("target");
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            for idx in 0..16u8 {
                let at = idx as usize * 4;
                px.bytes[at..at + 4].copy_from_slice(&[idx, 100 + idx, 200 + idx, 255]);
            }
        }
        // Positive x clips the right edge, clipped y spans both edges, and PACK_* adds
        // skipped pixels/rows plus alignment padding to every stride.
        let bytes = target
            .read_pixels_typed(0, 2, -1, 3, 6, GL_RGBA, GL_UNSIGNED_BYTE, 8, 5, 1, 1)
            .expect("readback");
        let mut expected = vec![0u8; 7 * 24];
        let rows = [
            None,
            None,
            Some((14u8, 15u8)),
            Some((10, 11)),
            Some((6, 7)),
            Some((2, 3)),
            None,
        ];
        for (dest_row, cols) in rows.iter().enumerate() {
            let Some((a, b)) = cols else { continue };
            let at = dest_row * 24 + 4;
            expected[at..at + 4].copy_from_slice(&[*a, 100 + a, 200 + a, 255]);
            expected[at + 4..at + 8].copy_from_slice(&[*b, 100 + b, 200 + b, 255]);
        }
        assert_eq!(bytes, expected);
    }

    #[test]
    fn read_pixels_typed_rejects_bad_requests() {
        let target = RenderTarget::new(2, 2, false, false).expect("target");
        let read = |format, ty, align, row_len, skip_px, skip_rows, w, h| {
            target.read_pixels_typed(
                0, 0, 0, w, h, format, ty, align, row_len, skip_px, skip_rows,
            )
        };
        assert_eq!(
            read(0x1234, GL_UNSIGNED_BYTE, 4, 0, 0, 0, 1, 1),
            Err(INVALID_ENUM)
        );
        assert_eq!(read(GL_RGBA, 0x1234, 4, 0, 0, 0, 1, 1), Err(INVALID_ENUM));
        // A non-integer format needs a float or byte type, and vice versa.
        assert_eq!(
            read(GL_RED, GL_UNSIGNED_INT, 4, 0, 0, 0, 1, 1),
            Err(INVALID_OPERATION)
        );
        assert_eq!(
            read(GL_RED_INTEGER, GL_FLOAT, 4, 0, 0, 0, 1, 1),
            Err(INVALID_OPERATION)
        );
        // Overflowing row or row-count arithmetic fails cleanly, never a panic.
        assert_eq!(
            read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, u32::MAX, 1, 1),
            Err(OUT_OF_MEMORY)
        );
        assert_eq!(
            read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 4, 16, 0, 2, 1),
            Err(INVALID_VALUE)
        );
        // A request past the readback cap fails before allocating.
        assert_eq!(
            read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0, u32::MAX, 1),
            Err(OUT_OF_MEMORY)
        );
        // Zero-sized reads are legal and empty.
        assert_eq!(
            read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0, 0, 0),
            Ok(Vec::new())
        );
    }

    #[test]
    fn read_pixels_typed_integer_formats_use_stored_values() {
        let mut target = RenderTarget::new(1, 1, false, false).expect("target");
        target.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(0, [1.0, 0.5, 0.0, 1.0], [true; 4]);
        let bytes = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA_INTEGER, GL_UNSIGNED_INT, 4, 0, 0, 0)
            .expect("readback");
        let ints: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        assert_eq!(ints, vec![255, 128, 0, 255]);
        let signed = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RED_INTEGER, GL_INT, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(signed, 255i32.to_le_bytes().to_vec());
    }

    #[test]
    fn read_pixels_typed_capped_rejects_row_length_understatement() {
        let target = RenderTarget::new(2, 2, false, false).expect("target");
        // PACK_ROW_LENGTH = 1 keeps the packed size at 4 bytes, so only the texel-count
        // guard can reject this before a million-pixel loop or a 4 MiB allocation.
        let err = target.read_pixels_typed_capped(
            0,
            0,
            0,
            1 << 20,
            1,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            4,
            1,
            0,
            0,
            4096,
        );
        assert_eq!(err, Err(OUT_OF_MEMORY));
    }

    #[test]
    fn srgb_read_pixels_returns_stored_bytes_or_decodes_floats() {
        let mut target = srgb_target(1, 1);
        match target.colors[0].as_mut().expect("plane") {
            ColorPlane::Rgba8(px) => px.bytes.copy_from_slice(&[128, 128, 128, 255]),
            ColorPlane::Rgba32F(_) => panic!("expected an 8-bit plane"),
        }
        // Fixed-point destinations see the stored sRGB byte, not a decoded round trip.
        let bytes = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
            .expect("readback");
        assert_eq!(bytes, vec![128, 128, 128, 255]);
        // Float destinations decode RGB through the sRGB table; alpha stays linear.
        let floats = target
            .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_FLOAT, 4, 0, 0, 0)
            .expect("readback");
        let rgba = f32s(&floats);
        assert!((rgba[0] - 0.21586).abs() < 1e-4, "{:?}", rgba);
        assert_eq!(rgba[0], rgba[1]);
        assert_eq!(rgba[1], rgba[2]);
        assert!((rgba[3] - 1.0).abs() < 1e-6, "{:?}", rgba);
    }

    #[test]
    fn fill_plane_f32_matches_reference_across_widths_and_values() {
        let values = [0.0f32, 1.0, 0.25, -0.0, f32::from_bits(0x3f80_0001)];
        for width in [1u32, 3, 5, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
            for height in [1u32, 3, 5] {
                let len = width as usize * height as usize;
                for value in values {
                    let mut buf: Vec<f32> = (0..len).map(|i| (i as f32) * 0.001 - 0.5).collect();
                    let before = buf.clone();
                    let rects = [
                        Rect {
                            x: 0,
                            y: 0,
                            w: width as i32,
                            h: height as i32,
                        },
                        Rect {
                            x: 0,
                            y: 0,
                            w: width as i32,
                            h: 1,
                        },
                        Rect {
                            x: 1,
                            y: 0,
                            w: width as i32 - 1,
                            h: height as i32,
                        },
                        Rect {
                            x: (width / 3) as i32,
                            y: (height / 2) as i32,
                            w: (width / 2).max(1) as i32,
                            h: (height / 2).max(1) as i32,
                        },
                    ];
                    for rect in rects {
                        if rect.x + rect.w > width as i32 || rect.y + rect.h > height as i32 {
                            continue;
                        }
                        buf.copy_from_slice(&before);
                        let mut expected = before.clone();
                        for y in rect.y..rect.y + rect.h {
                            for x in rect.x..rect.x + rect.w {
                                expected[y as usize * width as usize + x as usize] = value;
                            }
                        }
                        fill_plane_f32(&mut buf, width, height, rect, value);
                        for (actual, want) in buf.iter().zip(&expected) {
                            assert_eq!(
                                actual.to_bits(),
                                want.to_bits(),
                                "w={width} h={height} rect={rect:?} value={value:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn clear_depth_simd_paths_match_reference() {
        let (width, height) = (37u32, 23u32);
        let mut target = RenderTarget::new(width, height, true, false).expect("target");
        let mut expected = vec![1.0f32; width as usize * height as usize];
        let full = Rect {
            x: 0,
            y: 0,
            w: width as i32,
            h: height as i32,
        };
        let rect = Rect {
            x: 3,
            y: 5,
            w: 19,
            h: 11,
        };
        let rect2 = Rect {
            x: 11,
            y: 2,
            w: 9,
            h: 7,
        };
        let check = |target: &RenderTarget, expected: &[f32], label: &str| {
            let depth = target.depth.as_ref().expect("depth");
            for (i, (actual, want)) in depth.iter().zip(expected).enumerate() {
                assert_eq!(actual.to_bits(), want.to_bits(), "{label} at {i}");
            }
        };
        let apply_rect = |expected: &mut [f32], scissor: Rect, value: f32| {
            let r = Rect {
                x: scissor.x,
                y: height as i32 - scissor.y - scissor.h,
                w: scissor.w,
                h: scissor.h,
            };
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    expected[y as usize * width as usize + x as usize] = value;
                }
            }
        };

        target.clear_depth(0.0, true, None);
        target.materialize_depth();
        expected.fill(0.0);
        check(&target, &expected, "full zero");

        target.clear_depth(1.0, true, None);
        target.materialize_depth();
        expected.fill(1.0);
        check(&target, &expected, "full one");

        target.clear_depth(0.25, true, None);
        target.clear_depth(0.25, true, Some(rect));
        target.materialize_depth();
        expected.fill(0.25);
        check(&target, &expected, "deferred same value scissor");

        target.clear_depth(0.75, true, Some(rect2));
        target.materialize_depth();
        apply_rect(&mut expected, rect2, 0.75);
        check(&target, &expected, "scissored change");

        target.clear_depth(0.5, true, Some(full));
        target.materialize_depth();
        expected.fill(0.5);
        check(&target, &expected, "full scissor");

        target.clear_depth(1.0, true, None);
        target.clear_depth(0.5, true, Some(rect));
        target.materialize_depth();
        expected.fill(1.0);
        apply_rect(&mut expected, rect, 0.5);
        check(&target, &expected, "deferred different value scissor");
    }

    #[test]
    fn fill_rgba8_pattern_large_spans_match_reference() {
        let threshold = PATTERN_COPY_MIN_BYTES;
        for len in [
            threshold - 17,
            threshold - 4,
            threshold - 1,
            threshold,
            threshold + 1,
            threshold + 3,
            threshold + 16,
            threshold + 65,
            threshold * 2 + 3,
        ] {
            for packed in [[1u8, 2, 3, 4], [13, 13, 26, 255], [255, 0, 128, 7]] {
                let mut buf = vec![0xA5u8; len];
                fill_rgba8_pattern(&mut buf, packed);
                for (i, byte) in buf.iter().enumerate() {
                    assert_eq!(*byte, packed[i % 4], "len={len} i={i} packed={packed:?}");
                }
            }
        }
        let (width, height) = (257u32, 129u32);
        for rect in [
            Rect {
                x: 0,
                y: 0,
                w: width as i32,
                h: height as i32,
            },
            Rect {
                x: 0,
                y: 3,
                w: width as i32,
                h: 65,
            },
            Rect {
                x: 3,
                y: 2,
                w: 200,
                h: 100,
            },
        ] {
            for packed in [[9u8; 4], [13, 13, 26, 255], [1, 2, 3, 4]] {
                let mut buf: Vec<u8> = (0..width as usize * height as usize * 4)
                    .map(|i| (i as u8).wrapping_mul(29).wrapping_add(7))
                    .collect();
                let before = buf.clone();
                fill_rgba8_rect(&mut buf, width, height, rect, packed);
                for y in 0..height as i32 {
                    for x in 0..width as i32 {
                        let base = (y as usize * width as usize + x as usize) * 4;
                        let inside = x >= rect.x
                            && x < rect.x + rect.w
                            && y >= rect.y
                            && y < rect.y + rect.h;
                        let want = if inside {
                            packed
                        } else {
                            [
                                before[base],
                                before[base + 1],
                                before[base + 2],
                                before[base + 3],
                            ]
                        };
                        assert_eq!(&buf[base..base + 4], &want);
                    }
                }
            }
        }
    }

    #[test]
    fn read_pixels_typed_capped_picking_subrect_and_clamping() {
        let (width, height) = (7u32, 5u32);
        let mut target = RenderTarget::new(width, height, false, false).expect("target");
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            for idx in 0..(width * height) as usize {
                let base = idx as u8;
                px.bytes[idx * 4..idx * 4 + 4].copy_from_slice(&[
                    base,
                    base.wrapping_add(40),
                    base.wrapping_add(80),
                    255,
                ]);
            }
        }
        let read = |x: i32, y: i32, w: u32, h: u32, max_bytes: usize| {
            target.read_pixels_typed_capped(
                0,
                x,
                y,
                w,
                h,
                GL_RGBA,
                GL_UNSIGNED_BYTE,
                4,
                0,
                0,
                0,
                max_bytes,
            )
        };
        let pixel = |x: usize, y: usize| -> [u8; 4] {
            let base = y * width as usize + x;
            [
                base as u8,
                (base as u8).wrapping_add(40),
                (base as u8).wrapping_add(80),
                255,
            ]
        };
        for (gx, gy) in [(0, 0), (6, 0), (0, 4), (6, 4), (3, 2)] {
            let got = read(gx, gy, 1, 1, 4).expect("1x1 picking");
            let want = pixel(gx as usize, height as usize - 1 - gy as usize);
            assert_eq!(got, want, "pick ({gx},{gy})");
        }
        assert_eq!(read(0, 0, 1, 1, 3), Err(OUT_OF_MEMORY));
        assert_eq!(read(-1, 0, 1, 1, 4), Ok(vec![0u8; 4]));
        assert_eq!(read(0, -1, 1, 1, 4), Ok(vec![0u8; 4]));

        let sub = read(2, 1, 3, 2, 64).expect("sub-rect");
        let mut want_sub = Vec::new();
        for row in 0..2u32 {
            let ty = height - 1 - (1 + row);
            for col in 0..3u32 {
                want_sub.extend_from_slice(&pixel((2 + col) as usize, ty as usize));
            }
        }
        assert_eq!(sub, want_sub);

        let clamped = read(-2, -1, 5, 4, 256).expect("clamped");
        let mut want_clamped = vec![0u8; 5 * 4 * 4];
        for row in 0..4i32 {
            let gy = -1 + row;
            let ty = height as i32 - 1 - gy;
            if !(0..height as i32).contains(&ty) {
                continue;
            }
            for col in 0..5i32 {
                let gx = -2 + col;
                if !(0..width as i32).contains(&gx) {
                    continue;
                }
                let at = ((row * 5 + col) * 4) as usize;
                want_clamped[at..at + 4].copy_from_slice(&pixel(gx as usize, ty as usize));
            }
        }
        assert_eq!(clamped, want_clamped);

        let packed = target
            .read_pixels_typed_capped(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 3, 4, 1, 1, 256)
            .expect("align 3 pack");
        // Row bytes 16 round up to 3-byte alignment as 18; 3 rows total 54 bytes.
        assert_eq!(packed.len(), 54);
        for row in 0..2usize {
            let at = (row + 1) * 18 + 4;
            let ty = height as usize - 1 - row;
            assert_eq!(
                &packed[at..at + 8],
                &[
                    pixel(0, ty)[0],
                    pixel(0, ty)[1],
                    pixel(0, ty)[2],
                    pixel(0, ty)[3],
                    pixel(1, ty)[0],
                    pixel(1, ty)[1],
                    pixel(1, ty)[2],
                    pixel(1, ty)[3],
                ]
            );
        }
    }

    #[test]
    fn read_pixels_typed_capped_rgba32f_picking_and_subrect() {
        let (width, height) = (4u32, 3u32);
        let formats = [ColorFormat::Rgba32F];
        let mut target =
            RenderTarget::with_colors(width, height, &formats, false, false).expect("float target");
        for y in 0..height as usize {
            for x in 0..width as usize {
                let idx = y * width as usize + x;
                let color = [idx as f32 * 0.5 + 2.0, -(idx as f32), 0.25, 4.0];
                target.colors[0]
                    .as_mut()
                    .unwrap()
                    .write_rgba(idx, color, [true; 4]);
            }
        }
        let read = |x: i32, y: i32, w: u32, h: u32, max_bytes: usize| {
            target.read_pixels_typed_capped(0, x, y, w, h, GL_RGBA, GL_FLOAT, 4, 0, 0, 0, max_bytes)
        };
        let got = read(3, 2, 1, 1, 16).expect("float pick");
        assert_eq!(f32s(&got), vec![3.5, -3.0, 0.25, 4.0]);
        assert_eq!(read(3, 2, 1, 1, 15), Err(OUT_OF_MEMORY));
        let oob = read(-1, 0, 1, 1, 16).expect("oob float pick");
        assert_eq!(oob, vec![0u8; 16]);

        let sub = read(1, 0, 2, 2, 128).expect("float sub-rect");
        let mut want = Vec::new();
        for row in 0..2usize {
            let ty = height as usize - 1 - row;
            for col in 0..2usize {
                let idx = ty * width as usize + 1 + col;
                for value in [idx as f32 * 0.5 + 2.0, -(idx as f32), 0.25, 4.0] {
                    want.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        assert_eq!(sub, want);
    }
}
