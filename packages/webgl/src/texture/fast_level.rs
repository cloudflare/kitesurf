// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Which gather a 4-quad kernel uses: POT shift/mask, or row-major NPOT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GatherKind {
    Pot,
    Npot,
}

/// Runtime gather selection for the outer 16-pixel drivers, so POT and NPOT share one copy.
#[inline(always)]
pub(super) fn gather_kind(pot: bool) -> GatherKind {
    if pot {
        GatherKind::Pot
    } else {
        GatherKind::Npot
    }
}

/// Resolves `levels[idx]` into `out` for the 4-quad kernels; false when the level does not
/// fit. Outlined so the divergent arm keeps no inlined dispatch in its frame.
#[inline(never)]
pub(super) fn fast_level_at_into<'a>(
    pot: bool,
    levels: &'a [MipLevel],
    idx: usize,
    state: &SamplerState,
    out: &mut Option<FastLevel<'a>>,
) -> bool {
    let Some(level) = levels.get(idx) else {
        return false;
    };
    match fast_level(gather_kind(pot), level, state) {
        Some(level) => {
            *out = Some(level);
            true
        }
        None => false,
    }
}

/// One level of `kind` resolved for the 4-quad kernels, or `None` when its storage or size
/// does not fit. Packed `Rgb8`/`Rgb565` levels resolve here on the same two gathers.
#[inline(always)]
pub(super) fn fast_level<'a>(
    kind: GatherKind,
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<FastLevel<'a>> {
    let u8l = match kind {
        GatherKind::Pot => pot_u8_linear(level, state).map(FastLevel::Pot),
        GatherKind::Npot => npot_u8_linear(level, state).map(FastLevel::Npot),
    };
    let packed = || {
        packed_level(level, state.wrap_s, state.wrap_t)
            .filter(|p| p.kind() == kind)
            .map(FastLevel::Packed)
    };
    u8l.or_else(packed)
}

/// One level on whichever gather fits it, or `None` for sRGB and storage without a kernel.
#[inline(always)]
pub(super) fn any_fast_level<'a>(
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<FastLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    match pot_u8_linear(level, state) {
        Some(pot) => Some(FastLevel::Pot(pot)),
        None => match npot_u8_linear(level, state) {
            Some(npot) => Some(FastLevel::Npot(npot)),
            None => packed_level(level, state.wrap_s, state.wrap_t).map(FastLevel::Packed),
        },
    }
}

/// A resolved level, dispatching the POT, NPOT and packed gathers behind one API.
#[derive(Clone, Copy)]
pub(super) enum FastLevel<'a> {
    Pot(PotLevel<'a>),
    Npot(NpotLevel<'a>),
    Packed(PackedLevel<'a>),
}

impl core::fmt::Debug for FastLevel<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("FastLevel").field(&self.kind()).finish()
    }
}

impl FastLevel<'_> {
    /// Which gather this level uses, for the 16-wide entry points.
    #[inline(always)]
    pub(super) fn kind(&self) -> GatherKind {
        match self {
            Self::Pot(_) => GatherKind::Pot,
            Self::Npot(_) => GatherKind::Npot,
            Self::Packed(p) => p.kind(),
        }
    }

    /// One level's color for every active quad with `filter`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        match (self, filter) {
            (Self::Pot(p), FilterMode::Linear) => {
                sample_u8_linear_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Pot(p), FilterMode::Nearest) => {
                sample_u8_nearest_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Linear) => {
                sample_u8_linear_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Nearest) => {
                sample_u8_nearest_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Packed(p), filter) => p.quads(filter, u, v, qm, out),
        }
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match self {
            Self::Pot(p) => p.color(filter, u, v),
            Self::Npot(n) => n.color(filter, u, v),
            Self::Packed(p) => p.color(filter, u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn color_into(
        &self,
        filter: FilterMode,
        u: Lane4,
        v: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        match self {
            Self::Pot(p) => p.color_into(filter, u, v, out, q),
            Self::Npot(n) => n.color_into(filter, u, v, out, q),
            Self::Packed(p) => p.color_into(filter, u, v, out, q),
        }
    }
}

/// One resolved level's quad batch, outlined so callers keep no dispatch in their frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_quads(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    level.quads(filter, u, v, qm, out);
}

/// One quad's color on a resolved level, outlined so callers keep no dispatch in their frame.
#[inline(never)]
pub(super) fn fast_level_color(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
) -> [Lane4; 4] {
    level.color(filter, u, v)
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_color_into(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    level.color_into(filter, u, v, out, q);
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_color_into_at(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    level.color_into(filter, u.0[q], v.0[q], out, q);
}

/// Samples both levels of quad `q` and blends them straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_quad_two_levels(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    f: Lane4,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    let a = fast_level_color(low, filter, uq, vq);
    fast_level_color_into(high, filter, uq, vq, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), f);
}

/// One blended quad of [`sample_2d_lod_16_fast_divergent`]: computes the LOD fraction and
/// blends the two resolved levels into `out`, so the group loop keeps no vectors or floats
/// live across the call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_16_divergent_blend(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    clamped_lod: Lane4,
    q: usize,
    low_level: usize,
    max_f: f32,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let f = lod_quad_frac_clamped(clamped_lod, low_level, max_f);
    blend_quad_two_levels(low, high, filter, u, v, q, f, out);
}

/// Samples one resolved level of the `pot` gather for every active quad with `filter`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_fast_level_4quads(
    pot: bool,
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = fast_level(gather_kind(pot), level, state) else {
        return false;
    };
    level.quads(filter, u, v, qm, out);
    true
}

/// A row stride in the target's tap vector form, so kernels hoist its splat out of the quad loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type RowWidth = v128;
/// A row stride in the target's tap vector form, so kernels hoist its splat out of the quad loop.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) type RowWidth = usize;

/// Splats a row stride into the target's tap vector form.
#[inline(always)]
pub(super) fn row_width(w: usize) -> RowWidth {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4_splat(w as i32)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        w
    }
}

/// Row-major tap offsets in the target's tap vector form: `y * w + x` per lane.
#[inline(always)]
pub(super) fn row_offset_taps_w(xs: Tap4, ys: Tap4, w: RowWidth) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4_add(i32x4_mul(ys, w), xs)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        core::array::from_fn(|l| ys[l] * w + xs[l])
    }
}

/// True for the plain clamp/repeat tap rules the float kernels vectorize; mirrored repeat
/// keeps the exact scalar path.
#[inline(always)]
pub(super) fn plain_float_rule(rule: TapRule) -> bool {
    !matches!(rule.kind, TapKind::PotMirror | TapKind::NpotMirror)
}

/// Nearest taps for one plain clamp/repeat axis, matching `nearest_tap` bit for bit.
#[inline(always)]
pub(super) fn plain_nearest_taps(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i = crate::math::trunc_i32_bounded_v128(fl.0);
        match rule.kind {
            TapKind::PotRepeat => Some(v128_and(i, i32x4_splat(rule.bound))),
            TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
            _ => None,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        match rule.kind {
            TapKind::PotRepeat => Some(tap4_from_array(core::array::from_fn(|l| {
                ((fs[l] as i32) & rule.bound) as usize
            }))),
            TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
            _ => None,
        }
    }
}

/// Bilinear taps for one plain clamp/repeat axis, matching `wrap_coord` bit for bit.
#[inline(always)]
pub(super) fn plain_fast_taps(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    let x = c
        .mul(Lane4::splat_f32(rule.size() as f32))
        .sub(Lane4::splat_f32(0.5));
    let fl = x.floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
        let i1 = i32x4_add(i0, i32x4_splat(1));
        match rule.kind {
            TapKind::PotRepeat => {
                let hi = i32x4_splat(rule.bound);
                Some((v128_and(i0, hi), v128_and(i1, hi), fr))
            }
            TapKind::Clamp => {
                let lo = i32x4_splat(0);
                let hi = i32x4_splat(rule.bound);
                Some((
                    i32x4_min(i32x4_max(i0, lo), hi),
                    i32x4_min(i32x4_max(i1, lo), hi),
                    fr,
                ))
            }
            TapKind::NpotRepeat => {
                let (t0, t1) = rule.npot_repeat_taps(fl)?;
                Some((t0, t1, fr))
            }
            _ => None,
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let fs = fl.to_f32s();
        match rule.kind {
            TapKind::PotRepeat => {
                let taps: [(usize, usize); 4] = core::array::from_fn(|l| {
                    let i = fs[l] as i32;
                    (
                        ((i & rule.bound) as usize),
                        ((i.wrapping_add(1) & rule.bound) as usize),
                    )
                });
                Some((
                    tap4_from_array(core::array::from_fn(|l| taps[l].0)),
                    tap4_from_array(core::array::from_fn(|l| taps[l].1)),
                    fr,
                ))
            }
            TapKind::Clamp => {
                let taps: [(usize, usize); 4] = core::array::from_fn(|l| {
                    let i = fs[l] as i32;
                    (
                        i.clamp(0, rule.bound) as usize,
                        i.wrapping_add(1).clamp(0, rule.bound) as usize,
                    )
                });
                Some((
                    tap4_from_array(core::array::from_fn(|l| taps[l].0)),
                    tap4_from_array(core::array::from_fn(|l| taps[l].1)),
                    fr,
                ))
            }
            TapKind::NpotRepeat => {
                let (t0, t1) = rule.npot_repeat_taps(fl)?;
                Some((t0, t1, fr))
            }
            _ => None,
        }
    }
}

/// Reads one RGBA f32 texel at an index clamped to the non-empty slice.
#[inline(always)]
pub(super) fn f32_texel_at(pixels: &[[f32; 4]], index: usize, last: usize) -> Lane4 {
    let px = pixels[index.min(last)];
    Lane4::from_f32s(px[0], px[1], px[2], px[3])
}

/// One F32 quad's nearest texels transposed into channel-major lanes.
#[inline(always)]
pub(super) fn f32_nearest_quad_at(pixels: &[[f32; 4]], idx: Tap4, last: usize) -> [Lane4; 4] {
    Lane4::transpose4([
        f32_texel_at(pixels, tap_lane::<0>(idx), last),
        f32_texel_at(pixels, tap_lane::<1>(idx), last),
        f32_texel_at(pixels, tap_lane::<2>(idx), last),
        f32_texel_at(pixels, tap_lane::<3>(idx), last),
    ])
}

/// One F32 quad's bilinear texels in channel-major lanes, matching the scalar bilerp order.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn f32_linear_quad_at(
    pixels: &[[f32; 4]],
    p00: Tap4,
    p10: Tap4,
    p01: Tap4,
    p11: Tap4,
    fx: Lane4,
    fy: Lane4,
    last: usize,
) -> [Lane4; 4] {
    let (a, b) = (tap_array(p00), tap_array(p10));
    let (fxs, fys) = (fx.to_f32s(), fy.to_f32s());
    let mut tops = [Lane4::zero(); 4];
    for l in 0..4 {
        let c00 = f32_texel_at(pixels, a[l], last);
        let c10 = f32_texel_at(pixels, b[l], last);
        tops[l] = c00.add(c10.sub(c00).mul(Lane4::splat_f32(fxs[l])));
    }
    let (c, d) = (tap_array(p01), tap_array(p11));
    let mut lanes = [Lane4::zero(); 4];
    for l in 0..4 {
        let c01 = f32_texel_at(pixels, c[l], last);
        let c11 = f32_texel_at(pixels, d[l], last);
        let bot = c01.add(c11.sub(c01).mul(Lane4::splat_f32(fxs[l])));
        let top = tops[l];
        lanes[l] = top.add(bot.sub(top).mul(Lane4::splat_f32(fys[l])));
    }
    Lane4::transpose4(lanes)
}

/// One F32 quad's nearest texels on a clamp pair, transposed into channel lanes.
#[inline(always)]
pub(super) fn f32_nearest_clamp_quad(
    pixels: &[[f32; 4]],
    xa: ClampNearestAxis,
    ya: ClampNearestAxis,
    w_row: RowWidth,
    last: usize,
    uq: Lane4,
    vq: Lane4,
) -> [Lane4; 4] {
    let xs = xa.taps(uq);
    let ys = ya.taps(vq);
    f32_nearest_quad_at(pixels, row_offset_taps_w(xs, ys, w_row), last)
}

/// Writes one F32 nearest-clamp quad; callers pass `v` already flipped for top-down levels.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn f32_nearest_clamp_quad_out(
    pixels: &[[f32; 4]],
    out: &mut [Lane16; 4],
    q: usize,
    xa: ClampNearestAxis,
    ya: ClampNearestAxis,
    w_row: RowWidth,
    last: usize,
    u: &Lane16,
    v: &Lane16,
) {
    let quad = f32_nearest_clamp_quad(pixels, xa, ya, w_row, last, u.0[q], v.0[q]);
    write_quad_into(out, q, quad);
}

/// Nearest F32 quads on a `CLAMP_TO_EDGE` pair, matching the scalar wrap bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_nearest_clamp_4quads(
    pixels: &[[f32; 4]],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    // Callers slice to `count > 0`; proving non-empty drops the per-tap bounds check.
    assert!(!pixels.is_empty());
    let last = pixels.len() - 1;
    if qm == 0xF {
        let xa = ClampNearestAxis::new(w_max);
        let ya = ClampNearestAxis::new(h_max);
        let w_row = row_width(w);
        f32_nearest_clamp_quad_out(pixels, out, 0, xa, ya, w_row, last, u, v);
        f32_nearest_clamp_quad_out(pixels, out, 1, xa, ya, w_row, last, u, v);
        f32_nearest_clamp_quad_out(pixels, out, 2, xa, ya, w_row, last, u, v);
        f32_nearest_clamp_quad_out(pixels, out, 3, xa, ya, w_row, last, u, v);
    } else {
        sample_f32_nearest_clamp_4quads_partial(pixels, w, w_max, h_max, u, v, qm, out, last);
    }
}

/// Partial-mask arm of [`sample_f32_nearest_clamp_4quads`], leaving skipped quads untouched.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_nearest_clamp_4quads_partial(
    pixels: &[[f32; 4]],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
    last: usize,
) {
    let xa = ClampNearestAxis::new(w_max);
    let ya = ClampNearestAxis::new(h_max);
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let quad = f32_nearest_clamp_quad(pixels, xa, ya, w_row, last, u.0[q], v.0[q]);
        write_quad_into(out, q, quad);
    }
}

/// Nearest F32 quads on a plain wrap: transpose each quad's texels into channel lanes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_nearest_4quads(
    pixels: &[[f32; 4]],
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            return false;
        };
        let quad = f32_nearest_quad_at(pixels, row_offset_taps_w(xs, ys, w_row), last);
        write_quad_into(out, q, quad);
    }
    true
}

/// Linear F32 quads on a plain wrap: gather each lane's four corners, bilerp and transpose.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_linear_4quads(
    pixels: &[[f32; 4]],
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (plain_fast_taps(rs, u.0[q]), plain_fast_taps(rt, v.0[q])) else {
            return false;
        };
        let p00 = row_offset_taps_w(x.0, y.0, w_row);
        let p10 = row_offset_taps_w(x.1, y.0, w_row);
        let p01 = row_offset_taps_w(x.0, y.1, w_row);
        let p11 = row_offset_taps_w(x.1, y.1, w_row);
        let quad = f32_linear_quad_at(pixels, p00, p10, p01, p11, x.2, y.2, last);
        write_quad_into(out, q, quad);
    }
    true
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both F32 quad kernels outlined.
pub(super) type F32QuadFn =
    fn(&[[f32; 4]], usize, TapRule, TapRule, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

pub(super) const F32_QUADS: [F32QuadFn; 2] = [sample_f32_nearest_4quads, sample_f32_linear_4quads];

/// Samples one F32 level for every active quad with `filter`; false when the level is not F32
/// storage or an axis needs the exact scalar wrap. Plain clamp/repeat wraps gather four
/// texels per lane into a transpose, matching the scalar bilerp bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return false;
    }
    let TexelData::F32(data) = &level.data else {
        return false;
    };
    let pixels = data.as_chunks::<4>().0;
    let count = (w as usize).saturating_mul(h as usize);
    // One length check for the whole batch; every tap below is inside `0..count`.
    if count == 0 || pixels.len() != count {
        return false;
    }
    let v_flipped;
    let v = if level.y_flipped() {
        v_flipped = Lane16::splat_f32(1.0).sub(*v);
        &v_flipped
    } else {
        v
    };
    if filter == FilterMode::Nearest
        && state.wrap_s == WrapMode::ClampToEdge
        && state.wrap_t == WrapMode::ClampToEdge
    {
        sample_f32_nearest_clamp_4quads(
            pixels,
            w as usize,
            (w - 1) as i32,
            (h - 1) as i32,
            u,
            v,
            qm,
            out,
        );
        return true;
    }
    let rs = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        return false;
    }
    #[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
    if filter == FilterMode::Linear {
        if let (Some((xr, xb)), Some((yr, yb))) = (
            plain_axis_wrap(axis_wrap(w, state.wrap_s)),
            plain_axis_wrap(axis_wrap(h, state.wrap_t)),
        ) {
            if sample_f32_linear_plain_4quads(
                pixels, w as usize, h as usize, xb, yb, xr, yr, u, v, qm, out,
            ) {
                return true;
            }
        }
    }
    let idx = usize::from(filter == FilterMode::Linear);
    F32_QUADS[idx](pixels, w as usize, rs, rt, u, v, qm, out)
}

/// Gathers four compact depth texels at tap offsets, clamping to the non-empty slice.
#[inline(always)]
pub(super) fn depth_gather(depth: &[f32], taps: Tap4, last: usize) -> Lane4 {
    Lane4::from_f32s(
        depth[tap_lane::<0>(taps).min(last)],
        depth[tap_lane::<1>(taps).min(last)],
        depth[tap_lane::<2>(taps).min(last)],
        depth[tap_lane::<3>(taps).min(last)],
    )
}

/// Nearest compact-depth quads on a plain wrap, repeating depth into rgb with alpha 1.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_nearest_4quads(
    depth: &[f32],
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let one = Lane4::splat_f32(1.0);
    let Some(last) = depth.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (
            plain_nearest_taps(rs, u.0[q]),
            plain_nearest_taps(rt, v.0[q]),
        ) else {
            return false;
        };
        let value = depth_gather(depth, row_offset_taps_w(xs, ys, w_row), last);
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
    true
}

/// Linear compact-depth quads on a plain wrap, matching the scalar bilerp bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_linear_4quads(
    depth: &[f32],
    w: usize,
    rs: TapRule,
    rt: TapRule,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let one = Lane4::splat_f32(1.0);
    let Some(last) = depth.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (plain_fast_taps(rs, u.0[q]), plain_fast_taps(rt, v.0[q])) else {
            return false;
        };
        let d00 = depth_gather(depth, row_offset_taps_w(x.0, y.0, w_row), last);
        let d10 = depth_gather(depth, row_offset_taps_w(x.1, y.0, w_row), last);
        let d01 = depth_gather(depth, row_offset_taps_w(x.0, y.1, w_row), last);
        let d11 = depth_gather(depth, row_offset_taps_w(x.1, y.1, w_row), last);
        let top = d00.add(d10.sub(d00).mul(x.2));
        let bot = d01.add(d11.sub(d01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
    true
}

/// One compact-depth quad's nearest texels on a clamp pair.
#[inline(always)]
pub(super) fn depth_nearest_clamp_quad(
    depth: &[f32],
    xa: ClampNearestAxis,
    ya: ClampNearestAxis,
    w_row: RowWidth,
    last: usize,
    uq: Lane4,
    vq: Lane4,
) -> Lane4 {
    let xs = xa.taps(uq);
    let ys = ya.taps(vq);
    depth_gather(depth, row_offset_taps_w(xs, ys, w_row), last)
}

/// Nearest compact-depth quads on a `CLAMP_TO_EDGE` pair, on an already-flipped `v`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_nearest_clamp_4quads(
    depth: &[f32],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let Some(last) = depth.len().checked_sub(1) else {
        return;
    };
    if qm == 0xF {
        let one = Lane4::splat_f32(1.0);
        let xa = ClampNearestAxis::new(w_max);
        let ya = ClampNearestAxis::new(h_max);
        let w_row = row_width(w);
        for q in 0..4 {
            let value = depth_nearest_clamp_quad(depth, xa, ya, w_row, last, u.0[q], v.0[q]);
            out[0].0[q] = value;
            out[1].0[q] = value;
            out[2].0[q] = value;
            out[3].0[q] = one;
        }
    } else {
        sample_depth_nearest_clamp_4quads_partial(depth, w, w_max, h_max, u, v, qm, out, last);
    }
}

/// Partial-mask arm of [`sample_depth_nearest_clamp_4quads`], leaving skipped quads untouched.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_depth_nearest_clamp_4quads_partial(
    depth: &[f32],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
    last: usize,
) {
    let one = Lane4::splat_f32(1.0);
    let xa = ClampNearestAxis::new(w_max);
    let ya = ClampNearestAxis::new(h_max);
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let value = depth_nearest_clamp_quad(depth, xa, ya, w_row, last, u.0[q], v.0[q]);
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = one;
    }
}

/// Linear compact-depth quads on a `CLAMP_TO_EDGE` pair, on an already-flipped `v`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_linear_clamp_4quads(
    depth: &[f32],
    w: usize,
    w_max: i32,
    h_max: i32,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let Some(last) = depth.len().checked_sub(1) else {
        return;
    };
    let one = Lane4::splat_f32(1.0);
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let uq = u.0[q];
        let x = clamp_linear_taps(uq, w_max);
        let y = clamp_linear_taps(v.0[q], h_max);
        let d00 = depth_gather(depth, row_offset_taps_w(x.0, y.0, w_row), last);
        let d10 = depth_gather(depth, row_offset_taps_w(x.1, y.0, w_row), last);
        let top = d00.add(d10.sub(d00).mul(x.2));
        let d01 = depth_gather(depth, row_offset_taps_w(x.0, y.1, w_row), last);
        let d11 = depth_gather(depth, row_offset_taps_w(x.1, y.1, w_row), last);
        let bot = d01.add(d11.sub(d01).mul(x.2));
        let value = top.add(bot.sub(top).mul(y.2));
        // The scalar reference lerps the constant alpha, so a NaN fraction stays NaN.
        let alpha = one.add(one.sub(one).mul(x.2));
        let alpha = alpha.add(alpha.sub(alpha).mul(y.2));
        out[0].0[q] = value;
        out[1].0[q] = value;
        out[2].0[q] = value;
        out[3].0[q] = alpha;
    }
}

/// Runtime-indexed filter table so `wasm-opt -O3` keeps both depth quad kernels outlined.
pub(super) type DepthQuadFn =
    fn(&[f32], usize, TapRule, TapRule, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

pub(super) const DEPTH_QUADS: [DepthQuadFn; 2] =
    [sample_depth_nearest_4quads, sample_depth_linear_4quads];

/// Runtime-indexed filter table for the clamp-specialized depth quad kernels, whose
/// callers pass `v` already flipped: index is `usize::from(linear)`.
pub(super) type DepthClampQuadFn =
    fn(&[f32], usize, i32, i32, &Lane16, &Lane16, u8, &mut [Lane16; 4]);

pub(super) const DEPTH_CLAMP_QUADS: [DepthClampQuadFn; 2] = [
    sample_depth_nearest_clamp_4quads,
    sample_depth_linear_clamp_4quads,
];

/// Samples one compact depth level for every active quad with `filter`; false when the level
/// is not depth storage or an axis needs the exact scalar wrap. Depth repeats into rgb with
/// alpha 1, matching `read_texel_fmt` bit for bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return false;
    }
    let TexelData::Depth(data) = &level.data else {
        return false;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() < count {
        return false;
    }
    let depth = &data[..count];
    let v_flipped;
    let v = if level.y_flipped() {
        v_flipped = Lane16::splat_f32(1.0).sub(*v);
        &v_flipped
    } else {
        v
    };
    let idx = usize::from(filter == FilterMode::Linear);
    if state.wrap_s == WrapMode::ClampToEdge && state.wrap_t == WrapMode::ClampToEdge {
        DEPTH_CLAMP_QUADS[idx](
            depth,
            w as usize,
            (w - 1) as i32,
            (h - 1) as i32,
            u,
            v,
            qm,
            out,
        );
        return true;
    }
    let rs = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        return false;
    }
    DEPTH_QUADS[idx](depth, w as usize, rs, rt, u, v, qm, out)
}

/// Bilinear taps for a plain POT repeat/clamp pair with the wrap kinds chosen at runtime,
/// matching scalar `wrap_coord` bit for bit with separate multiply and subtract.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn f32_plain_taps_pair(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul(Lane4::splat_f32((x_bound + 1) as f32)).sub(half);
    let y = v.mul(Lane4::splat_f32((y_bound + 1) as f32)).sub(half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Bilinear blend of one pixel's four RGBA texels, within a few ULP of scalar `lerp4`.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn f32_bilerp_lane(
    pixels: &[[f32; 4]],
    p00: usize,
    p10: usize,
    p01: usize,
    p11: usize,
    fx: Lane4,
    fy: Lane4,
    last: usize,
) -> Lane4 {
    let c00 = f32_texel_at(pixels, p00, last);
    let c10 = f32_texel_at(pixels, p10, last);
    let top = c10.sub(c00).mul_add(fx, c00);
    let c01 = f32_texel_at(pixels, p01, last);
    let c11 = f32_texel_at(pixels, p11, last);
    let bot = c11.sub(c01).mul_add(fx, c01);
    bot.sub(top).mul_add(fy, top)
}

/// One quad's bilinear F32 color from its resolved axis taps.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn f32_plain_quad(
    pixels: &[[f32; 4]],
    x: QuadAxis,
    y: QuadAxis,
    w_row: RowWidth,
    last: usize,
) -> [Lane4; 4] {
    let (a, b, c, d) = (
        tap_array(row_offset_taps_w(x.0, y.0, w_row)),
        tap_array(row_offset_taps_w(x.1, y.0, w_row)),
        tap_array(row_offset_taps_w(x.0, y.1, w_row)),
        tap_array(row_offset_taps_w(x.1, y.1, w_row)),
    );
    let lanes = core::array::from_fn(|l| {
        f32_bilerp_lane(
            pixels,
            a[l],
            b[l],
            c[l],
            d[l],
            splat_lane4(x.2, l),
            splat_lane4(y.2, l),
            last,
        )
    });
    Lane4::transpose4(lanes)
}

/// Linear F32 batch for plain POT repeat or clamp wraps; false when a repeat coordinate is
/// past the exact tap range, letting the caller fall back to the scalar-wrap kernel.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_linear_general_4quads(
    pixels: &[[f32; 4]],
    w: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(last) = pixels.len().checked_sub(1) else {
        return false;
    };
    let w_row = row_width(w);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((x, y)) =
            f32_plain_taps_pair(x_bound, y_bound, x_repeat, y_repeat, u.0[q], v.0[q])
        else {
            return false;
        };
        write_quad_into(out, q, f32_plain_quad(pixels, x, y, w_row, last));
    }
    true
}

/// Linear F32 batch for plain POT repeat or clamp wraps, with the wrap kinds passed at
/// runtime; false when the level length does not match or a coordinate is past the exact
/// tap range, letting the caller fall back to the scalar-wrap kernel.
#[cfg(any(test, all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_f32_linear_plain_4quads(
    pixels: &[[f32; 4]],
    w: usize,
    h: usize,
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let count = w.saturating_mul(h);
    if count == 0 || pixels.len() != count {
        return false;
    }
    sample_f32_linear_general_4quads(
        pixels, w, x_bound, y_bound, x_repeat, y_repeat, u, v, qm, out,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gl_level(w: u32, h: u32, format: TexFormat, data: TexelData, flipped: bool) -> MipLevel {
        let data = if flipped {
            match data {
                TexelData::F32(f) => {
                    let mut rows = Vec::with_capacity(f.len());
                    let row = w as usize * 4;
                    for r in (0..h as usize).rev() {
                        rows.extend_from_slice(&f[r * row..(r + 1) * row]);
                    }
                    TexelData::F32(std::rc::Rc::new(rows))
                }
                TexelData::Depth(d) => {
                    let mut rows = Vec::with_capacity(d.len());
                    let row = w as usize;
                    for r in (0..h as usize).rev() {
                        rows.extend_from_slice(&d[r * row..(r + 1) * row]);
                    }
                    TexelData::Depth(std::rc::Rc::new(rows))
                }
                other => other,
            }
        } else {
            data
        };
        let mut level = MipLevel::new(w, h, 1, format, data);
        level.set_y_flipped(flipped);
        level
    }

    fn f32_texels(w: u32, h: u32) -> Vec<f32> {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[
                    ((x * 3 + y * 5) % 13) as f32 * 0.0625 - 0.25,
                    ((x + y * 2) % 7) as f32 * 0.125,
                    ((x * 5 + y) % 11) as f32 * 0.0625,
                    ((y * 3 + x) % 5) as f32 * 0.25,
                ]);
            }
        }
        data
    }

    fn depth_texels(w: u32, h: u32) -> Vec<f32> {
        (0..(w * h) as usize)
            .map(|i| ((i * 7) % 17) as f32 / 16.0)
            .collect()
    }

    fn quad_lanes(rows: [[f32; 4]; 4]) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_f32s(rows[q][0], rows[q][1], rows[q][2], rows[q][3])
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_level_matches_scalar(
        level: &MipLevel,
        state: &SamplerState,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        got: &[Lane16; 4],
        label: &str,
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                for (c, channel) in got.iter().enumerate() {
                    assert_eq!(
                        channel.0[q].to_bits(),
                        [0u32; 4],
                        "{label} inactive q{q} c{c} was written"
                    );
                }
                continue;
            }
            let us = u.0[q].to_f32s();
            let vs = v.0[q].to_f32s();
            for l in 0..4 {
                let v_ref = if level.y_flipped() {
                    1.0 - vs[l]
                } else {
                    vs[l]
                };
                let want = sample_level(level, us[l], v_ref, filter, state.wrap_s, state.wrap_t);
                let got_lane = [
                    got[0].0[q].to_f32s()[l],
                    got[1].0[q].to_f32s()[l],
                    got[2].0[q].to_f32s()[l],
                    got[3].0[q].to_f32s()[l],
                ];
                for (c, (&got_c, &want_c)) in got_lane.iter().zip(&want).enumerate() {
                    assert_eq!(
                        got_c.to_bits(),
                        want_c.to_bits(),
                        "{label} q{q} l{l} c{c}: got {got_c} want {want_c}"
                    );
                }
            }
        }
    }

    /// F32 nearest clamp batches stay bit-exact to the scalar sampler across formats,
    /// flips, partial masks, and non-finite or out-of-range coordinates.
    #[test]
    fn f32_nearest_clamp_4quads_matches_scalar_for_formats_flip_and_edges() {
        let us = quad_lanes([
            [-0.5f32, 0.0, 0.25, 1.0],
            [1.5, 2.0, -1.0, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [0.75, 0.125, 0.875, 0.375],
        ]);
        let vs = quad_lanes([
            [0.0f32, 0.25, 1.0, -0.25],
            [0.5, 1.25, -1.5, 2.0],
            [0.5, 0.5, 0.5, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        ]);
        let us_repeat = quad_lanes([
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        let vs_repeat = quad_lanes([
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        for format in [TexFormat::Rgba32F, TexFormat::Rgba16F] {
            for (w, h) in [(8u32, 8u32), (5, 3)] {
                for flipped in [false, true] {
                    let level = gl_level(
                        w,
                        h,
                        format,
                        TexelData::F32(std::rc::Rc::new(f32_texels(w, h))),
                        flipped,
                    );
                    for (wrap, u, v) in [
                        (WrapMode::ClampToEdge, &us, &vs),
                        (WrapMode::Repeat, &us_repeat, &vs_repeat),
                    ] {
                        if wrap == WrapMode::Repeat && (w, h) != (8, 8) {
                            continue;
                        }
                        let state = SamplerState {
                            min_filter: FilterMode::Nearest,
                            mag_filter: FilterMode::Nearest,
                            mip_filter: MipFilterMode::None,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        for qm in [0xF, 0x5, 0x8, 0x1] {
                            let mut got = [Lane16::zero(); 4];
                            assert!(
                                sample_f32_level_4quads(
                                    &level,
                                    &state,
                                    FilterMode::Nearest,
                                    u,
                                    v,
                                    qm,
                                    &mut got
                                ),
                                "{format:?} {w}x{h} {wrap:?} flipped={flipped} qm={qm:#x}"
                            );
                            assert_level_matches_scalar(
                                &level,
                                &state,
                                FilterMode::Nearest,
                                u,
                                v,
                                qm,
                                &got,
                                &format!("f32 {format:?} {wrap:?} flipped={flipped} qm={qm:#x}"),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Depth clamp batches stay bit-exact to the scalar sampler across filters, flips,
    /// partial masks, and edge or non-finite coordinates.
    #[test]
    fn depth_clamp_4quads_matches_scalar_for_filters_flip_and_edges() {
        let us = quad_lanes([
            [-0.5f32, 0.0, 0.25, 1.0],
            [1.5, 2.0, -1.0, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [0.75, 0.125, 0.875, 0.375],
        ]);
        let vs = quad_lanes([
            [0.0f32, 0.25, 1.0, -0.25],
            [0.5, 1.25, -1.5, 2.0],
            [0.5, 0.5, 0.5, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        ]);
        let us_repeat = quad_lanes([
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        let vs_repeat = quad_lanes([
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        for (w, h) in [(8u32, 8u32), (5, 3)] {
            for flipped in [false, true] {
                let level = gl_level(
                    w,
                    h,
                    TexFormat::Depth32F,
                    TexelData::Depth(std::rc::Rc::new(depth_texels(w, h))),
                    flipped,
                );
                for filter in [FilterMode::Nearest, FilterMode::Linear] {
                    for (wrap, u, v) in [
                        (WrapMode::ClampToEdge, &us, &vs),
                        (WrapMode::Repeat, &us_repeat, &vs_repeat),
                    ] {
                        if wrap == WrapMode::Repeat && (w, h) != (8, 8) {
                            continue;
                        }
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        for qm in [0xF, 0x5, 0x8, 0x1] {
                            let mut got = [Lane16::zero(); 4];
                            assert!(
                                sample_depth_level_4quads(
                                    &level, &state, filter, u, v, qm, &mut got
                                ),
                                "{w}x{h} {filter:?} {wrap:?} flipped={flipped} qm={qm:#x}"
                            );
                            assert_level_matches_scalar(
                                &level,
                                &state,
                                filter,
                                u,
                                v,
                                qm,
                                &got,
                                &format!(
                                    "depth {w}x{h} {filter:?} {wrap:?} \
                                     flipped={flipped} qm={qm:#x}"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}
