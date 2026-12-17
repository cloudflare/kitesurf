// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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

    pub const fn to_gl(self) -> u32 {
        match self {
            Self::Zero => 0x0000,
            Self::One => 0x0001,
            Self::SrcColor => 0x0300,
            Self::OneMinusSrcColor => 0x0301,
            Self::DstColor => 0x0306,
            Self::OneMinusDstColor => 0x0307,
            Self::SrcAlpha => 0x0302,
            Self::OneMinusSrcAlpha => 0x0303,
            Self::DstAlpha => 0x0304,
            Self::OneMinusDstAlpha => 0x0305,
            Self::ConstantColor => 0x8001,
            Self::OneMinusConstantColor => 0x8002,
            Self::ConstantAlpha => 0x8003,
            Self::OneMinusConstantAlpha => 0x8004,
            Self::SrcAlphaSaturate => 0x0308,
        }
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

    pub const fn to_gl(self) -> u32 {
        match self {
            Self::Add => 0x8006,
            Self::Subtract => 0x800A,
            Self::ReverseSubtract => 0x800B,
            Self::Min => 0x8007,
            Self::Max => 0x8008,
        }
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
pub(super) fn blend_factor(
    factor: BlendFactor,
    src: [f32; 4],
    dst: [f32; 4],
    constant: [f32; 4],
) -> [f32; 4] {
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
pub(super) fn blend_equation(eq: BlendEquation, src: f32, dst: f32) -> f32 {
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

    pub const fn to_gl(self) -> u32 {
        match self {
            Self::Never => 0x0200,
            Self::Less => 0x0201,
            Self::Equal => 0x0202,
            Self::Lequal => 0x0203,
            Self::Greater => 0x0204,
            Self::Notequal => 0x0205,
            Self::Gequal => 0x0206,
            Self::Always => 0x0207,
        }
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

    pub const fn to_gl(self) -> u32 {
        match self {
            Self::Keep => 0x1E00,
            Self::Zero => 0x0000,
            Self::Replace => 0x1E01,
            Self::Incr => 0x1E02,
            Self::IncrWrap => 0x8507,
            Self::Decr => 0x1E03,
            Self::DecrWrap => 0x8508,
            Self::Invert => 0x150A,
        }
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
