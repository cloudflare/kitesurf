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
    /// `(gl enum, factor)` pairs for `glBlendFunc`, in `BlendFactor` declaration order.
    const FROM_GL: [(u32, Self); 15] = [
        (0x0000, Self::Zero),
        (0x0001, Self::One),
        (0x0300, Self::SrcColor),
        (0x0301, Self::OneMinusSrcColor),
        (0x0306, Self::DstColor),
        (0x0307, Self::OneMinusDstColor),
        (0x0302, Self::SrcAlpha),
        (0x0303, Self::OneMinusSrcAlpha),
        (0x0304, Self::DstAlpha),
        (0x0305, Self::OneMinusDstAlpha),
        (0x8001, Self::ConstantColor),
        (0x8002, Self::OneMinusConstantColor),
        (0x8003, Self::ConstantAlpha),
        (0x8004, Self::OneMinusConstantAlpha),
        (0x0308, Self::SrcAlphaSaturate),
    ];

    pub fn from_gl(value: u32) -> Option<Self> {
        Self::FROM_GL
            .iter()
            .find(|&&(gl, _)| gl == value)
            .map(|&(_, factor)| factor)
    }

    pub const fn to_gl(self) -> u32 {
        Self::FROM_GL[self as usize].0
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
    /// `(gl enum, equation)` pairs for `glBlendEquation`, in declaration order.
    const FROM_GL: [(u32, Self); 5] = [
        (0x8006, Self::Add),
        (0x800A, Self::Subtract),
        (0x800B, Self::ReverseSubtract),
        (0x8007, Self::Min),
        (0x8008, Self::Max),
    ];

    pub fn from_gl(value: u32) -> Option<Self> {
        Self::FROM_GL
            .iter()
            .find(|&&(gl, _)| gl == value)
            .map(|&(_, eq)| eq)
    }

    pub const fn to_gl(self) -> u32 {
        Self::FROM_GL[self as usize].0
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
    if state.eq_rgb == state.eq_alpha {
        if state.eq_rgb == BlendEquation::Min {
            return core::array::from_fn(|i| src[i].min(dst[i]));
        }
        if state.eq_rgb == BlendEquation::Max {
            return core::array::from_fn(|i| src[i].max(dst[i]));
        }
    }
    // `ReverseSubtract` alpha shares the RGB factors of the premultiplied mode.
    let reverse = state.eq_alpha == BlendEquation::ReverseSubtract;
    if state.eq_rgb != BlendEquation::Add || !(state.eq_alpha == BlendEquation::Add || reverse) {
        return blend_rgba_general(src, dst, state);
    }
    // Each common factor resolves to a closed form, which keeps `src * sf + dst * df`
    // bit-identical to the general path while skipping the per-factor arrays.
    let sa = src[3];
    let inv = 1.0 - sa;
    let rgb = match (state.src_rgb, state.dst_rgb) {
        (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha) => ([sa; 3], [inv; 3]),
        (BlendFactor::One, BlendFactor::OneMinusSrcAlpha) => ([1.0; 3], [inv; 3]),
        (BlendFactor::One, BlendFactor::One) => ([1.0; 3], [1.0; 3]),
        (BlendFactor::SrcAlpha, BlendFactor::One) => ([sa; 3], [1.0; 3]),
        // The `dst * 0.0` term keeps negative-zero and NaN results bit-identical.
        (BlendFactor::DstColor, BlendFactor::Zero) => ([dst[0], dst[1], dst[2]], [0.0; 3]),
        _ => return blend_rgba_general(src, dst, state),
    };
    let alpha = match (state.src_alpha, state.dst_alpha) {
        (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha) => (sa, inv),
        (BlendFactor::Zero, BlendFactor::One) => (0.0, 1.0),
        (BlendFactor::One, BlendFactor::OneMinusSrcAlpha) => (1.0, inv),
        (BlendFactor::One, BlendFactor::One) => (1.0, 1.0),
        (BlendFactor::SrcAlpha, BlendFactor::One) => (sa, 1.0),
        _ => return blend_rgba_general(src, dst, state),
    };
    let alpha = if reverse {
        dst[3] * alpha.1 - src[3] * alpha.0
    } else {
        src[3] * alpha.0 + dst[3] * alpha.1
    };
    [
        src[0] * rgb.0[0] + dst[0] * rgb.1[0],
        src[1] * rgb.0[1] + dst[1] * rgb.1[1],
        src[2] * rgb.0[2] + dst[2] * rgb.1[2],
        alpha,
    ]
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
    /// `(gl enum, func)` pairs for `glDepthFunc`/`glStencilFunc`, in declaration order.
    const FROM_GL: [(u32, Self); 8] = [
        (0x0200, Self::Never),
        (0x0201, Self::Less),
        (0x0202, Self::Equal),
        (0x0203, Self::Lequal),
        (0x0204, Self::Greater),
        (0x0205, Self::Notequal),
        (0x0206, Self::Gequal),
        (0x0207, Self::Always),
    ];

    pub fn from_gl(value: u32) -> Option<Self> {
        Self::FROM_GL
            .iter()
            .find(|&&(gl, _)| gl == value)
            .map(|&(_, func)| func)
    }

    pub const fn to_gl(self) -> u32 {
        Self::FROM_GL[self as usize].0
    }

    #[inline(always)]
    pub fn test_f32(self, a: f32, b: f32) -> bool {
        self.test(a, b)
    }

    #[inline(always)]
    pub fn test_u8(self, a: u8, b: u8) -> bool {
        self.test(a, b)
    }

    /// The comparison both `test_f32` and `test_u8` share; NaN compares false everywhere.
    #[inline(always)]
    fn test<T: PartialOrd>(self, a: T, b: T) -> bool {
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
    /// `(gl enum, op)` pairs for `glStencilOp`, in declaration order.
    const FROM_GL: [(u32, Self); 8] = [
        (0x1E00, Self::Keep),
        (0x0000, Self::Zero),
        (0x1E01, Self::Replace),
        (0x1E02, Self::Incr),
        (0x8507, Self::IncrWrap),
        (0x1E03, Self::Decr),
        (0x8508, Self::DecrWrap),
        (0x150A, Self::Invert),
    ];

    pub fn from_gl(value: u32) -> Option<Self> {
        Self::FROM_GL
            .iter()
            .find(|&&(gl, _)| gl == value)
            .map(|&(_, op)| op)
    }

    pub const fn to_gl(self) -> u32 {
        Self::FROM_GL[self as usize].0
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

#[cfg(test)]
mod tests {
    use super::*;

    /// `to_gl` indexes each table by the enum's declaration order, so this pins the pairing.
    #[test]
    fn gl_tables_match_declaration_order() {
        for &(gl, factor) in &BlendFactor::FROM_GL {
            assert_eq!(factor.to_gl(), gl);
        }
        for &(gl, eq) in &BlendEquation::FROM_GL {
            assert_eq!(eq.to_gl(), gl);
        }
        for &(gl, func) in &CompareFunc::FROM_GL {
            assert_eq!(func.to_gl(), gl);
        }
        for &(gl, op) in &StencilOp::FROM_GL {
            assert_eq!(op.to_gl(), gl);
        }
    }
}
