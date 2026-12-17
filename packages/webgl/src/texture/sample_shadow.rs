// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Decodes a `GL_TEXTURE_COMPARE_FUNC` and applies ES 3.0 §3.8.14 Table 3.21:
/// the comparison is `D_ref op D_t`, so `ref_z` is the left operand and the
/// stored depth the right one (`LEQUAL` is lit when `ref_z <= depth`).
pub(super) fn compare_pass(func: u32, depth: f32, ref_z: f32) -> f32 {
    let pass = match func {
        0x0200 => false,
        0x0201 => ref_z < depth,
        0x0202 => ref_z == depth,
        0x0203 => ref_z <= depth,
        0x0204 => ref_z > depth,
        0x0205 => ref_z != depth,
        0x0206 => ref_z >= depth,
        _ => true,
    };
    if pass {
        1.0
    } else {
        0.0
    }
}

/// `sampler2DShadow`: one lane's comparison, with 2x2 PCF when the filter is `LINEAR`.
#[inline(never)]
pub(super) fn sample_shadow_lane(
    tex: &Texture,
    state: &SamplerState,
    u_bits: u32,
    v_bits: u32,
    ref_bits: u32,
) -> f32 {
    let Some((window, dims)) = tex.level_window(0, state) else {
        return 0.0;
    };
    let Some(level) = window.first() else {
        return 0.0;
    };
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return 0.0;
    }
    let ref_bits = clamp_ref_bits(ref_bits);
    let v_bits = if level.y_flipped() {
        (1.0f32 - f32::from_bits(v_bits)).to_bits()
    } else {
        v_bits
    };
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    let depth_at = |x: usize, y: usize| read_depth_bits(level, y * w as usize + x);
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    if linear {
        let (x0, x1, fx_bits) = wrap_coord_bits(u_bits, w, state.wrap_s);
        let (y0, y1, fy_bits) = wrap_coord_bits(v_bits, h, state.wrap_t);
        let c00 = compare_depth_bits(func, depth_at(x0, y0), ref_bits);
        let c10 = compare_depth_bits(func, depth_at(x1, y0), ref_bits);
        let c01 = compare_depth_bits(func, depth_at(x0, y1), ref_bits);
        let c11 = compare_depth_bits(func, depth_at(x1, y1), ref_bits);
        pcf_bits(c00, c10, c01, c11, fx_bits, fy_bits)
    } else {
        let xi = wrap_nearest_bits(u_bits, w, state.wrap_s);
        let yi = wrap_nearest_bits(v_bits, h, state.wrap_t);
        compare_depth_bits(func, depth_at(xi, yi), ref_bits) as f32
    }
}

/// Clamps a lane of reference depths the way `clamp_ref_bits` does; only comparisons read the
/// result, so the `-0.0` sign and NaN operand order of `max`/`min` do not change any output.
#[inline(always)]
pub(super) fn clamp_ref_lane(z: Lane4) -> Lane4 {
    let zero = Lane4::zero();
    let finite = z.abs().le(Lane4::splat_f32(f32::MAX));
    let clamped = zero.max(z).min(Lane4::splat_f32(1.0));
    Lane4::select(finite, clamped, zero)
}

/// `compare_pass` over four lanes as 1.0/0.0 values, keeping `D_ref op D_t`.
#[inline(always)]
pub(super) fn shadow_compare_lane(func: u32, depth: Lane4, ref_z: Lane4) -> Lane4 {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let mask = match func {
        0x0200 => return zero,
        0x0201 => depth.gt(ref_z),
        0x0202 => depth.eq(ref_z),
        0x0203 => depth.ge(ref_z),
        0x0204 => depth.lt(ref_z),
        0x0205 => depth.ne(ref_z),
        0x0206 => depth.le(ref_z),
        _ => return one,
    };
    Lane4::select(mask, one, zero)
}

/// Stored depth source of a shadow level, matching `read_depth_bits` per texel.
pub(super) trait ShadowDepthSource: Copy {
    fn at(&self, index: usize) -> f32;
    fn trimmed(&self, texels: usize) -> Option<Self>;
    fn at_masked(&self, index: usize, mask: usize) -> f32;
}

/// Compact depth storage: one `f32` per texel.
#[derive(Clone, Copy)]
pub(super) struct DepthSource<'a>(pub(super) &'a [f32]);
impl ShadowDepthSource for DepthSource<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).copied().unwrap_or(0.0)
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        self.0[index & mask]
    }
}

/// Expanded float storage: first channel of each RGBA texel.
#[derive(Clone, Copy)]
pub(super) struct F32Source<'a>(pub(super) &'a [[f32; 4]]);
impl ShadowDepthSource for F32Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| px[0])
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        self.0[index & mask][0]
    }
}

/// Expanded RGBA8 storage: first channel normalized by 255.
#[derive(Clone, Copy)]
pub(super) struct U8Source<'a>(pub(super) &'a [[u8; 4]]);
impl ShadowDepthSource for U8Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| from_u8(px[0]))
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        from_u8(self.0[index & mask][0])
    }
}

/// Half-float storage: first channel of each RGBA texel.
#[derive(Clone, Copy)]
pub(super) struct F16Source<'a>(pub(super) &'a [[u16; 4]]);
impl ShadowDepthSource for F16Source<'_> {
    #[inline(always)]
    fn at(&self, index: usize) -> f32 {
        self.0.get(index).map_or(0.0, |px| f16_to_f32(px[0]))
    }
    #[inline(always)]
    fn trimmed(&self, texels: usize) -> Option<Self> {
        self.0.get(..texels).map(Self)
    }
    #[inline(always)]
    fn at_masked(&self, index: usize, mask: usize) -> f32 {
        f16_to_f32(self.0[index & mask][0])
    }
}

/// Loads the four lanes of one POT shadow corner from vector taps.
#[inline(always)]
pub(super) fn shadow_depth_corner_pot<S: ShadowDepthSource>(
    src: S,
    x: Tap4,
    y: Tap4,
    w_shift: u32,
    mask: usize,
) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let idx = v128_or(i32x4_shl(y, w_shift), x);
        let [a, b, c, d] = tap_array(idx);
        Lane4::from_f32s(
            src.at_masked(a, mask),
            src.at_masked(b, mask),
            src.at_masked(c, mask),
            src.at_masked(d, mask),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let xs = tap_array(x);
        let ys = tap_array(y);
        let idx = [
            (ys[0] << w_shift) | xs[0],
            (ys[1] << w_shift) | xs[1],
            (ys[2] << w_shift) | xs[2],
            (ys[3] << w_shift) | xs[3],
        ];
        Lane4::from_f32s(
            src.at_masked(idx[0], mask),
            src.at_masked(idx[1], mask),
            src.at_masked(idx[2], mask),
            src.at_masked(idx[3], mask),
        )
    }
}

/// One linear POT shadow quad over a trimmed source; false past the tap range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_quad_pot<S: ShadowDepthSource>(
    src: S,
    texels: usize,
    w_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    func: u32,
    u: Lane4,
    v: Lane4,
    ref_z: Lane4,
    active: Lane4,
    out: &mut [Lane4; 4],
    q: usize,
) -> bool {
    if texels == 0 {
        return false;
    }
    let Some(src) = src.trimmed(texels) else {
        return false;
    };
    let mask = texels - 1;
    let Some((x, y)) = fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, u, v) else {
        return false;
    };
    let refs = clamp_ref_lane(ref_z);
    let d00 = shadow_depth_corner_pot(src, x.0, y.0, w_shift, mask);
    let d10 = shadow_depth_corner_pot(src, x.1, y.0, w_shift, mask);
    let d01 = shadow_depth_corner_pot(src, x.0, y.1, w_shift, mask);
    let d11 = shadow_depth_corner_pot(src, x.1, y.1, w_shift, mask);
    let c00 = shadow_compare_lane(func, d00, refs);
    let c10 = shadow_compare_lane(func, d10, refs);
    let c01 = shadow_compare_lane(func, d01, refs);
    let c11 = shadow_compare_lane(func, d11, refs);
    let top = c00.add(c10.sub(c00).mul(x.2));
    let bot = c01.add(c11.sub(c01).mul(x.2));
    let value = top.add(bot.sub(top).mul(y.2));
    let mask_active = active.ne(Lane4::zero());
    out[q] = Lane4::select(mask_active, value, Lane4::zero());
    true
}

/// Batched linear POT shadow kernel over a trimmed source, returning `None` past the tap range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_4quads_pot<S: ShadowDepthSource>(
    src: S,
    texels: usize,
    w_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    func: u32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if texels == 0 {
        return None;
    }
    let mut out = [Lane4::zero(); 4];
    for q in 0..4 {
        let done = sample_shadow_quad_pot(
            src,
            texels,
            w_shift,
            x_repeat,
            x_bound,
            y_repeat,
            y_bound,
            func,
            u.0[q],
            v.0[q],
            ref_z.0[q],
            active.0[q],
            &mut out,
            q,
        );
        if !done {
            return None;
        }
    }
    Some(Lane16(out))
}

/// Chooses the POT plain kernel when available, else the generic shadow kernel.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_source<S: ShadowDepthSource>(
    src: S,
    w: usize,
    h: usize,
    pot_plain: Option<(bool, i32, bool, i32)>,
    ws: TapRule,
    wt: TapRule,
    func: u32,
    linear: bool,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if let Some((x_repeat, x_bound, y_repeat, y_bound)) = pot_plain {
        return sample_shadow_4quads_pot(
            src,
            w * h,
            w.trailing_zeros(),
            x_repeat,
            x_bound,
            y_repeat,
            y_bound,
            func,
            u,
            v,
            ref_z,
            active,
        );
    }
    sample_shadow_4quads(src, w, ws, wt, func, linear, u, v, ref_z, active)
}

/// Batched `sampler2DShadow` kernel for one depth source, returning `None` for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_4quads<S: ShadowDepthSource>(
    src: S,
    w: usize,
    ws: TapRule,
    wt: TapRule,
    func: u32,
    linear: bool,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    let mut out = [Lane4::zero(); 4];
    for (q, slot) in out.iter_mut().enumerate() {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let value = if linear {
            let x = fast_taps_rule(ws, u.0[q])?;
            let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2);
            let y = fast_taps_rule(wt, v.0[q])?;
            let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2);
            let depth = |xs: [usize; 4], ys: [usize; 4]| {
                Lane4::from_f32s(
                    src.at(ys[0] * w + xs[0]),
                    src.at(ys[1] * w + xs[1]),
                    src.at(ys[2] * w + xs[2]),
                    src.at(ys[3] * w + xs[3]),
                )
            };
            let c00 = shadow_compare_lane(func, depth(x0, y0), refs);
            let c10 = shadow_compare_lane(func, depth(x1, y0), refs);
            let c01 = shadow_compare_lane(func, depth(x0, y1), refs);
            let c11 = shadow_compare_lane(func, depth(x1, y1), refs);
            let top = c00.add(c10.sub(c00).mul(fx));
            let bot = c01.add(c11.sub(c01).mul(fx));
            top.add(bot.sub(top).mul(fy))
        } else {
            let (Some(xs), Some(ys)) = (nearest_rule_4(ws, u.0[q]), nearest_rule_4(wt, v.0[q]))
            else {
                return None;
            };
            let (xs, ys) = (tap_array(xs), tap_array(ys));
            let d = Lane4::from_f32s(
                src.at(ys[0] * w + xs[0]),
                src.at(ys[1] * w + xs[1]),
                src.at(ys[2] * w + xs[2]),
                src.at(ys[3] * w + xs[3]),
            );
            shadow_compare_lane(func, d, refs)
        };
        let mask = active.0[q].ne(Lane4::zero());
        *slot = Lane4::select(mask, value, Lane4::zero());
    }
    Some(Lane16(out))
}

/// `D_t op D_ref` compare mask for the LESS and LEQUAL shadow compares the tight clamp kernel
/// handles. `lequal_mask` is all-ones for `LEQUAL` and zero for `LESS`, so the compare stays
/// branchless inside the quad loop.
#[inline(always)]
pub(super) fn shadow_compare_clamped_mask(lequal_mask: Lane4, depth: Lane4, refs: Lane4) -> Lane4 {
    depth.gt(refs).or(depth.eq(refs).and(lequal_mask))
}

/// `D_t op D_ref` compare for one quad, keeping a single predicted branch on the compare func.
#[inline(always)]
pub(super) fn shadow_compare_clamped(func: u32, depth: Lane4, refs: Lane4) -> Lane4 {
    let mask = if func == 0x0203 {
        depth.ge(refs)
    } else {
        depth.gt(refs)
    };
    Lane4::select(mask, Lane4::splat_f32(1.0), Lane4::zero())
}

/// Hoisted float splats for one `CLAMP_TO_EDGE` nearest axis.
#[derive(Clone, Copy)]
pub(super) struct ClampNearestAxis {
    size_f: Lane4,
    max_f: Lane4,
    zero: Lane4,
}

impl ClampNearestAxis {
    #[inline(always)]
    pub(super) fn new(max: i32) -> Self {
        Self {
            size_f: Lane4::splat_f32((max + 1) as f32),
            max_f: Lane4::splat_f32(max as f32),
            zero: Lane4::splat_f32(0.0),
        }
    }

    /// Nearest taps for one `CLAMP_TO_EDGE` axis, matching `wrap_index`'s clamp bit for bit.
    #[inline(always)]
    pub(super) fn taps(self, c: Lane4) -> Tap4 {
        let x = c.mul(self.size_f);
        // `pmax(zero, x)` maps NaN and negatives to 0; `pmin` then caps infinity at `max`.
        let clamped = self.max_f.min(self.zero.max(x));
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            crate::math::trunc_i32_bounded_v128(clamped.0)
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fs = clamped.to_f32s();
            tap4_from_array(core::array::from_fn(|l| fs[l] as i32 as usize))
        }
    }
}

/// Nearest taps for one `CLAMP_TO_EDGE` axis, matching `wrap_index`'s clamp bit for bit.
#[inline(always)]
pub(super) fn clamp_nearest_taps(c: Lane4, max: i32) -> Tap4 {
    ClampNearestAxis::new(max).taps(c)
}

/// Bilinear taps for one `CLAMP_TO_EDGE` axis, matching `wrap_coord`'s clamp bit for bit.
#[inline(always)]
pub(super) fn clamp_linear_taps(c: Lane4, max: i32) -> QuadAxis {
    let x = c
        .mul(Lane4::splat_f32((max + 1) as f32))
        .sub(Lane4::splat_f32(0.5));
    let fl = x.floor();
    let fr = x.sub(fl);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let zero = Lane4::splat_f32(0.0);
        let max_f = Lane4::splat_f32(max as f32);
        let i0f = max_f.min(zero.max(fl));
        let i0 = crate::math::trunc_i32_bounded_v128(i0f.0);
        let i1_next = i32x4_min(i32x4_add(i0, i32x4_splat(1)), i32x4_splat(max));
        // Scalar `fl as i64` saturates at +2^63; its `wrapping_add(1)` wraps to 0.
        let huge = fl.ge(Lane4::splat_f32(9_223_372_036_854_775_808.0));
        let zero_i = i32x4_splat(0);
        let i1 = lane_select_i32(zero_i, i1_next, fl.lt(zero).or(huge).0);
        (i0, i1, fr)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        let mut t0 = [0usize; 4];
        let mut t1 = [0usize; 4];
        for l in 0..4 {
            let i0 = fs[l] as i64;
            let i1 = i0.wrapping_add(1);
            t0[l] = i0.clamp(0, max as i64) as usize;
            t1[l] = i1.clamp(0, max as i64) as usize;
        }
        (tap4_from_array(t0), tap4_from_array(t1), fr)
    }
}

/// Tight nearest `sampler2DShadow` batch for compact depth with clamp wraps and LESS/LEQUAL.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_depth_nearest_clamp_16(
    depth: &[f32],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    func: u32,
) -> Lane16 {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let lequal_mask = if func == 0x0203 {
        Lane4::all_ones()
    } else {
        zero
    };
    // Callers slice to `count > 0`; proving non-empty drops the per-tap bounds check.
    assert!(!depth.is_empty());
    let last = depth.len() - 1;
    let xa = ClampNearestAxis::new(w_max);
    let ya = ClampNearestAxis::new(h_max);
    let w_row = row_width(w);
    let mut out = [zero; 4];
    for (q, slot) in out.iter_mut().enumerate() {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let xs = xa.taps(u.0[q]);
        let ys = ya.taps(v.0[q]);
        let d = depth_gather(depth, row_offset_taps_w(xs, ys, w_row), last);
        let mask = shadow_compare_clamped_mask(lequal_mask, d, refs);
        let value = one.mask_zero(mask);
        let active_mask = active.0[q].ne(zero);
        *slot = value.mask_zero(active_mask);
    }
    Lane16(out)
}

/// Tight linear `sampler2DShadow` batch for compact depth with clamp wraps and LESS/LEQUAL.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_depth_linear_clamp_16(
    depth: &[f32],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    func: u32,
) -> Lane16 {
    let zero = Lane4::zero();
    // Callers slice to `count > 0`; proving non-empty drops the per-tap bounds check.
    assert!(!depth.is_empty());
    let last = depth.len() - 1;
    let mut out = [zero; 4];
    for (q, slot) in out.iter_mut().enumerate() {
        let refs = clamp_ref_lane(ref_z.0[q]);
        let x = clamp_linear_taps(u.0[q], w_max);
        let y = clamp_linear_taps(v.0[q], h_max);
        let d00 = depth_gather(depth, row_offset_taps(x.0, y.0, w), last);
        let d10 = depth_gather(depth, row_offset_taps(x.1, y.0, w), last);
        let d01 = depth_gather(depth, row_offset_taps(x.0, y.1, w), last);
        let d11 = depth_gather(depth, row_offset_taps(x.1, y.1, w), last);
        let c00 = shadow_compare_clamped(func, d00, refs);
        let c10 = shadow_compare_clamped(func, d10, refs);
        let c01 = shadow_compare_clamped(func, d01, refs);
        let c11 = shadow_compare_clamped(func, d11, refs);
        let top = c00.add(c10.sub(c00).mul(x.2));
        let bot = c01.add(c11.sub(c01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        let active_mask = active.0[q].ne(zero);
        *slot = Lane4::select(active_mask, value, zero);
    }
    Lane16(out)
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both tight clamp kernels outlined.
pub(super) type ShadowDepthClampFn =
    fn(&[f32], usize, i32, i32, &Lane16, &Lane16, &Lane16, &Lane16, u32) -> Lane16;

pub(super) const SHADOW_DEPTH_CLAMP: [ShadowDepthClampFn; 2] = [
    sample_shadow_depth_nearest_clamp_16,
    sample_shadow_depth_linear_clamp_16,
];

/// Tight `sampler2DShadow` batch for compact depth levels with `CLAMP_TO_EDGE` wraps and
/// LESS/LEQUAL compares; `None` for other wraps, compare functions, or truncated storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_shadow_depth_clamp_16(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    if state.wrap_s != WrapMode::ClampToEdge || state.wrap_t != WrapMode::ClampToEdge {
        return None;
    }
    let (window, dims) = tex.level_window(0, state)?;
    let level = window.first()?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return None;
    }
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    if func != 0x0201 && func != 0x0203 {
        return None;
    }
    let TexelData::Depth(data) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return None;
    }
    let depth = &data[..count];
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    let idx = usize::from(linear);
    Some(SHADOW_DEPTH_CLAMP[idx](
        depth,
        w as usize,
        (w - 1) as i32,
        (h - 1) as i32,
        u,
        v,
        ref_z,
        active,
        func,
    ))
}

/// Batched shadow entry: resolves the window and depth source once per 16-lane batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_16_fast(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Option<Lane16> {
    let (window, dims) = tex.level_window(0, state)?;
    let level = window.first()?;
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return Some(Lane16([Lane4::zero(); 4]));
    }
    let func = if state.compare_mode == 0x884E {
        state.compare_func
    } else {
        0x0203
    };
    let linear = state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
    let ws = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let wt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    let pot_plain = if linear && w.is_power_of_two() && h.is_power_of_two() {
        match (plain_tap_rule(ws), plain_tap_rule(wt)) {
            (Some((xr, xb)), Some((yr, yb))) => Some((xr, xb, yr, yb)),
            _ => None,
        }
    } else {
        None
    };
    let wu = w as usize;
    let hu = h as usize;
    match &level.data {
        TexelData::Depth(d) => sample_shadow_source(
            DepthSource(d),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::F32(d) => sample_shadow_source(
            F32Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::U8(d) => sample_shadow_source(
            U8Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        TexelData::F16(d) => sample_shadow_source(
            F16Source(d.as_chunks::<4>().0),
            wu,
            hu,
            pot_plain,
            ws,
            wt,
            func,
            linear,
            u,
            v,
            ref_z,
            active,
        ),
        _ => None,
    }
}

/// One lane of `sampler2DShadow`, writing `out[l]` so the caller keeps the result array
/// in memory instead of vector registers across calls.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_lane_into(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q: usize,
    l: usize,
    out: &mut [f32; 4],
) {
    let q = q & 3;
    let l = l & 3;
    if lane_f32(active.0[q], l) == 0.0 {
        return;
    }
    out[l] = sample_shadow_lane(
        tex,
        state,
        lane_f32(u.0[q], l).to_bits(),
        lane_f32(v.0[q], l).to_bits(),
        lane_f32(ref_z.0[q], l).to_bits(),
    );
}

/// One quad of `sampler2DShadow` comparisons, outlined so the 16-lane caller keeps no
/// vector lanes live across the scalar lane samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_quad(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q: usize,
) -> Lane4 {
    let mut c = [0.0f32; 4];
    for l in 0..4 {
        sample_2d_shadow_lane_into(tex, state, u, v, ref_z, active, q, l, &mut c);
    }
    Lane4::from_f32s(c[0], c[1], c[2], c[3])
}

/// Two quads of `sampler2DShadow` comparisons, loaded from the 16-lane inputs so the
/// caller keeps only a result pair live across the second call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_pair(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
    q0: usize,
    q1: usize,
) -> [Lane4; 2] {
    let q0 = q0 & 3;
    let q1 = q1 & 3;
    [
        sample_2d_shadow_quad(tex, state, u, v, ref_z, active, q0),
        sample_2d_shadow_quad(tex, state, u, v, ref_z, active, q1),
    ]
}

/// Shadow-kernel dispatch table: the runtime index keeps `wasm-opt -O3` from folding the
/// generic format kernels into `sample_2d_shadow_16_impl`.
pub(super) type ShadowFastFn =
    fn(&Texture, &SamplerState, &Lane16, &Lane16, &Lane16, &Lane16) -> Option<Lane16>;

pub(super) const SHADOW_FAST: [ShadowFastFn; 2] =
    [sample_shadow_depth_clamp_16, sample_2d_shadow_16_fast];

/// The four quads of `sample_2d_shadow_16`, outlined so the caller is a thin wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_16_impl(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let clamp = state.wrap_s == WrapMode::ClampToEdge && state.wrap_t == WrapMode::ClampToEdge;
    let idx = usize::from(!clamp);
    let flipped = tex
        .level_window(0, state)
        .and_then(|(window, _)| window.first())
        .is_some_and(MipLevel::y_flipped);
    let v_flipped;
    let v_fast = if flipped {
        v_flipped = Lane16::splat_f32(1.0).sub(*v);
        &v_flipped
    } else {
        v
    };
    if let Some(result) = SHADOW_FAST[idx](tex, state, u, v_fast, ref_z, active) {
        return result;
    }
    if let Some(result) = SHADOW_FAST[idx ^ 1](tex, state, u, v_fast, ref_z, active) {
        return result;
    }
    sample_2d_shadow_16_scalar(tex, state, u, v, ref_z, active)
}

/// Cold per-lane shadow fallback for compact formats and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_shadow_16_scalar(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    ref_z: &Lane16,
    active: &Lane16,
) -> Lane16 {
    let lo = sample_2d_shadow_pair(tex, state, u, v, ref_z, active, 0, 1);
    let hi = sample_2d_shadow_pair(tex, state, u, v, ref_z, active, 2, 3);
    Lane16([lo[0], lo[1], hi[0], hi[1]])
}
