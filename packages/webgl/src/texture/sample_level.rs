// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![allow(dead_code)]

use super::*;

/// Flips `v` to compensate for a top-down (`y_flipped`) level; identity for GL-ordered levels.
#[inline(always)]
pub(super) fn flip_v_scalar(level: &MipLevel, v: f32) -> f32 {
    if level.y_flipped() {
        1.0 - v
    } else {
        v
    }
}

/// Flips `v` lanes to compensate for a top-down (`y_flipped`) level.
#[inline(always)]
pub(super) fn flip_v_lanes(level: &MipLevel, v: Lane4) -> Lane4 {
    if level.y_flipped() {
        Lane4::splat_f32(1.0).sub(v)
    } else {
        v
    }
}

/// Flips four `v` lanes to compensate for a top-down (`y_flipped`) level.
#[inline(always)]
pub(super) fn flip_v_us(level: &MipLevel, vs: [f32; 4]) -> [f32; 4] {
    if level.y_flipped() {
        [1.0 - vs[0], 1.0 - vs[1], 1.0 - vs[2], 1.0 - vs[3]]
    } else {
        vs
    }
}

/// True when any lane of quad `q` in `out` is a negative zero.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn quad_has_neg_zero(out: &[Lane16; 4], q: usize) -> bool {
    let q = q & 3;
    let neg = i32x4_splat(i32::MIN);
    let m = v128_or(
        v128_or(i32x4_eq(out[0].0[q].0, neg), i32x4_eq(out[1].0[q].0, neg)),
        v128_or(i32x4_eq(out[2].0[q].0, neg), i32x4_eq(out[3].0[q].0, neg)),
    );
    Lane4(m).mask_any()
}

/// Host replay of [`quad_has_neg_zero`].
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn quad_has_neg_zero(out: &[Lane16; 4], q: usize) -> bool {
    let q = q & 3;
    (0..4).any(|c| out[c].0[q].to_bits().contains(&0x8000_0000))
}

/// Truncates lane 0 of a non-negative finite vector to an index clamped to `max`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn level_index_of(v: Lane4, max: usize) -> usize {
    let i = crate::math::trunc_i32_bounded_v128(v.0);
    (i32x4_extract_lane::<0>(i) as u32 as usize).min(max)
}

/// Host replay of [`level_index_of`], matching the scalar saturating cast.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn level_index_of(v: Lane4, max: usize) -> usize {
    (v.to_f32s()[0] as usize).min(max)
}

/// Lane mask of axes where all three absolute components are finite. The `i32x4_max` of the
/// three non-negative abs bit patterns is one of the inputs, so one compare rejects NaN and
/// infinity in every axis.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cube_finite_axes(ax: Lane4, ay: Lane4, az: Lane4, inf: Lane4) -> Lane4 {
    Lane4(i32x4_max(i32x4_max(ax.0, ay.0), az.0)).lt(inf)
}

/// Uniform-face cube projection: `(face, s, t)` when all four lanes select one face with a
/// finite, non-zero major axis. `face` holds that index in every lane, matching the
/// [`cube_face_quad`] shape so callers index it with [`cube_face_index`].
#[inline(always)]
pub(super) fn cube_project_uniform(x: Lane4, y: Lane4, z: Lane4) -> Option<(Lane4, Lane4, Lane4)> {
    let zero = Lane4::zero();
    let inf = Lane4::splat_f32(f32::INFINITY);
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let ax_ge_ay = ax.ge(ay);
    let ax_ge_az = ax.ge(az);
    let ay_ge_az = ay.ge(az);
    let x_major = ax_ge_ay.and(ax_ge_az);
    let y_major = x_major.not().and(ay_ge_az);
    let xm = x_major.bitmask();
    let ym = y_major.bitmask();
    let (axis, m, coord) = if xm == 0xF {
        (0usize, ax, x)
    } else if ym == 0xF {
        (1usize, ay, y)
    } else if (xm | ym) == 0 {
        (2usize, az, z)
    } else {
        return None;
    };
    // Finite components and a positive major axis reject zero, NaN and infinity, where the
    // scalar table selects face 0 at the face centre.
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let finite = ax.lt(inf).and(ay.lt(inf)).and(az.lt(inf));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let finite = cube_finite_axes(ax, ay, az, inf);
    if !finite.and(m.gt(zero)).mask_all() {
        return None;
    }
    let pos = coord.gt(zero);
    let pm = pos.bitmask();
    if pm != 0 && pm != 0xF {
        return None;
    }
    let sign = Lane4::splat_f32(-0.0);
    let pos_sign = pos.and(sign);
    let neg_sign = pos_sign.xor(sign);
    let (sc, tc) = match axis {
        0 => (z.xor(pos_sign), y.neg()),
        1 => (x, z.xor(neg_sign)),
        _ => (x.xor(neg_sign), y.neg()),
    };
    let half = Lane4::splat_f32(0.5);
    let inv = half.div(m);
    let s = sc.mul_add(inv, half);
    let t = tc.mul_add(inv, half);
    let face = Lane4::splat_f32((axis * 2 + usize::from(pm == 0)) as f32);
    Some((face, s, t))
}

/// Samples one lane of a mixed-filter quad into `out[channel][lane]`, so the caller keeps
/// no lane vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_lane_into(
    level: &MipLevel,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    use_min: u8,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let filter = if use_min & (1 << lane) != 0 {
        state.min_filter
    } else {
        state.mag_filter
    };
    let c = sample_level(
        level,
        us[lane],
        flip_v_scalar(level, vs[lane]),
        filter,
        state.wrap_s,
        state.wrap_t,
    );
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Per-lane min/mag decision for one quad, outlined so the caller keeps no rho vector
/// across the threshold call and the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn quad_use_min<const REQUIRE_FINITE: bool>(
    us: &[f32; 4],
    vs: &[f32; 4],
    width: u32,
    height: u32,
    mag_rho: f32,
) -> u8 {
    let rho = quad_rho(*us, *vs, width, height);
    let mut use_min = 0u8;
    for (lane, &r) in rho.iter().enumerate() {
        if (!REQUIRE_FINITE || r.is_finite()) && r > mag_rho {
            use_min |= 1 << lane;
        }
    }
    use_min
}

/// `sample_level_lanes_into` from the scalar lane arrays, outlined so the fast paths of
/// the mixed-filter caller keep no vector values across the threshold helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_lanes_into_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    sample_level_lanes_into(level, u, v, filter, wrap_s, wrap_t, out, q);
}

/// Per-lane mixed-filter level-0 sampling, outlined so the equal-filter fast path keeps no
/// rho arrays or lane results in its frame.
#[inline(never)]
pub(super) fn sample_level0_quad_mixed(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    // `lod <= 0` selects the mag filter, so the rho test avoids the log2. Compute the
    // exp2-backed threshold first so no vector result is live across that call.
    let mag = state.mag_rho();
    let rho = quad_rho(us, vs, width, height);
    let mut use_min = 0u8;
    for (lane, &r) in rho.iter().enumerate() {
        if r > mag {
            use_min |= 1 << lane;
        }
    }
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut out, lane);
    }
    lanes_from(out)
}

/// Samples level 0 for a sampler without a mip filter, so no LOD is computed.
pub(super) fn sample_level0_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    if state.min_filter == state.mag_filter {
        return sample_level_quad(level, us, vs, state.min_filter, state.wrap_s, state.wrap_t);
    }
    sample_level0_quad_mixed(level, us, vs, state, width, height)
}

/// Per-lane mixed-filter single-level sampling, outlined for the same reason.
#[inline(never)]
pub(super) fn sample_single_level_quad_mixed(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    // `lod <= 0` selects the mag filter, so the rho test avoids the log2. Compute the
    // exp2-backed threshold first so no vector result is live across that call.
    let mag_rho = state.mag_rho();
    let rho = quad_rho(us, vs, width, height);
    let mut use_min = 0u8;
    for (lane, &r) in rho.iter().enumerate() {
        if r.is_finite() && r > mag_rho {
            use_min |= 1 << lane;
        }
    }
    if use_min == 0 {
        return sample_level_quad(level, us, vs, state.mag_filter, wrap_s, wrap_t);
    }
    if use_min == 0xF {
        return sample_level_quad(level, us, vs, state.min_filter, wrap_s, wrap_t);
    }
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut out, lane);
    }
    lanes_from(out)
}

/// Samples the only reachable level for a mip-filtered sampler, matching `sample_2d_lod`.
pub(super) fn sample_single_level_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    if state.min_filter == state.mag_filter {
        return sample_level_quad(level, us, vs, state.mag_filter, state.wrap_s, state.wrap_t);
    }
    sample_single_level_quad_mixed(level, us, vs, state, width, height)
}

/// Samples `levels` 4-wide at one uniform quad LOD, dispatching the mip filter once.
pub(super) fn sample_levels_quad(
    levels: &[MipLevel],
    us: [f32; 4],
    vs: [f32; 4],
    state: &SamplerState,
    lod: f32,
) -> [Lane4; 4] {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    // A missing level or a non-finite or non-positive LOD selects the mag filter, as in
    // `sample_face_lod`; `get` keeps every level lookup panic-free.
    let Some(first) = levels.first() else {
        return [Lane4::zero(); 4];
    };
    let lod = state.clamp_lod(lod);
    if !lod.is_finite() || lod <= 0.0 {
        return sample_level_quad(first, us, vs, state.mag_filter, wrap_s, wrap_t);
    }
    let max_level = levels.len().saturating_sub(1);
    let l = lod.min(max_level as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_level_quad(first, us, vs, state.min_filter, wrap_s, wrap_t),
        MipFilterMode::Nearest => {
            let idx = (round_nonneg(l) as usize).min(max_level);
            let Some(level) = levels.get(idx) else {
                return [Lane4::zero(); 4];
            };
            sample_level_quad(level, us, vs, state.min_filter, wrap_s, wrap_t)
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(max_level);
            let hi = (lo + 1).min(max_level);
            let Some(low) = levels.get(lo) else {
                return [Lane4::zero(); 4];
            };
            let a = sample_level_quad(low, us, vs, state.min_filter, wrap_s, wrap_t);
            if hi == lo {
                return a;
            }
            let Some(high) = levels.get(hi) else { return a };
            let b = sample_level_quad(high, us, vs, state.min_filter, wrap_s, wrap_t);
            let f = Lane4::splat_f32(l - lo as f32);
            core::array::from_fn(|c| a[c].add(b[c].sub(a[c]).mul(f)))
        }
    }
}

/// Samples one cube face 4-wide when every lane of the quad landed on that face.
pub(super) fn sample_cube_face_quad(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: [f32; 4],
    ts: [f32; 4],
) -> [Lane4; 4] {
    let Some(level) = window.first() else {
        return [Lane4::zero(); 4];
    };
    let (w, h) = dims;
    if state.mip_filter == MipFilterMode::None {
        return sample_level0_quad(level, ss, ts, state, w, h);
    }
    if window.len() <= 1 {
        return sample_single_level_quad(level, ss, ts, state, w, h);
    }
    let u = Lane4::from_f32s(ss[0], ss[1], ss[2], ss[3]);
    let v = Lane4::from_f32s(ts[0], ts[1], ts[2], ts[3]);
    let lod = state.implicit_lod(u, v, w, h);
    sample_levels_quad(window, ss, ts, state, lod)
}

/// Resolves one cube face level to POT RGBA8 pixels when the fast linear kernel applies.
pub(super) fn cube_pot_level(level: &MipLevel) -> Option<(&[[u8; 4]], u32, u32)> {
    let (w, h) = (level.width, level.height);
    if w == 0
        || h == 0
        || !w.is_power_of_two()
        || !h.is_power_of_two()
        || level.is_srgb()
        || level.format.is_u8_integer()
    {
        return None;
    }
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let count = (w as usize).saturating_mul(h as usize);
    let pixels = bytes.as_chunks::<4>().0.get(..count)?;
    Some((pixels, w, h))
}

/// Mirrored-wrap POT RGBA8 cube face level; kept out of the plain-wrap helper's frame.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_pot_mirror_level_into(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
        return false;
    };
    let (Some(x), Some(y)) = (fast_taps_lane(ws, ss), fast_taps_lane(wt, ts)) else {
        return false;
    };
    blend_quad_masked_into(out, q, pixels, w.trailing_zeros(), x, y);
    true
}

/// Gathers the four corner words of one POT cube quad into per-pixel vectors; each corner
/// is built after its four masked texel loads so only four indices stay live at once.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cube_masked_corners(
    pixels: &[[u8; 4]],
    mask: usize,
    row0: v128,
    row1: v128,
    x0: v128,
    x1: v128,
) -> [v128; 4] {
    let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
    let corner = |row: v128, col: v128| {
        let idx = v128_or(row, col);
        u32x4(
            texel(tap_lane::<0>(idx)),
            texel(tap_lane::<1>(idx)),
            texel(tap_lane::<2>(idx)),
            texel(tap_lane::<3>(idx)),
        )
    };
    let c00 = corner(row0, x0);
    let c10 = corner(row0, x1);
    let c01 = corner(row1, x0);
    let c11 = corner(row1, x1);
    [c00, c10, c01, c11]
}

/// Linear POT RGBA8 cube face sample over validated `w * h` face pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_pot_level_linear_valid_into(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    y_flipped: bool,
    state: &SamplerState,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (ss, ts) = (
        *ss,
        if y_flipped {
            Lane4::splat_f32(1.0).sub(*ts)
        } else {
            *ts
        },
    );
    let (x_repeat, x_bound) = match state.wrap_s {
        WrapMode::Repeat => (true, (w - 1) as i32),
        WrapMode::ClampToEdge => (false, (w - 1) as i32),
        WrapMode::MirroredRepeat => {
            return cube_pot_mirror_level_into(pixels, w, h, state, ss, ts, out, q);
        }
    };
    let (y_repeat, y_bound) = match state.wrap_t {
        WrapMode::Repeat => (true, (h - 1) as i32),
        WrapMode::ClampToEdge => (false, (h - 1) as i32),
        WrapMode::MirroredRepeat => {
            return cube_pot_mirror_level_into(pixels, w, h, state, ss, ts, out, q);
        }
    };
    let Some((x, y)) = fast_taps_pot_pair_dyn(x_bound, y_bound, x_repeat, y_repeat, ss, ts) else {
        return false;
    };
    let w_shift = w.trailing_zeros();
    let (wx, wy) = (fixed_weights4(x.2), fixed_weights4(y.2));
    let row0 = i32x4_shl(y.0, w_shift);
    let row1 = i32x4_shl(y.1, w_shift);
    let mask = pixels.len() - 1;
    let corners = if x_taps_uniform(x.0, x.1) && rows_uniform(row0, row1) {
        let texel = |index: usize| u32::from_le_bytes(pixels[index & mask]);
        let (xa, xb) = (tap_lane::<0>(x.0), tap_lane::<0>(x.1));
        let (r0, r1) = (tap_lane::<0>(row0), tap_lane::<0>(row1));
        let (t00, t10, t01, t11) = (
            texel(r0 | xa),
            texel(r0 | xb),
            texel(r1 | xa),
            texel(r1 | xb),
        );
        [
            i32x4_splat(t00 as i32),
            i32x4_splat(t10 as i32),
            i32x4_splat(t01 as i32),
            i32x4_splat(t11 as i32),
        ]
    } else {
        cube_masked_corners(pixels, mask, row0, row1, x.0, x.1)
    };
    let ch = bilerp_rgba8_quad_v(corners[0], corners[1], corners[2], corners[3], wx, wy);
    let scale = Lane4::splat_f32(INV_255_65536);
    let q = q & 3;
    out[0].0[q] = Lane4(f32x4_convert_i32x4(ch[0])).mul(scale);
    out[1].0[q] = Lane4(f32x4_convert_i32x4(ch[1])).mul(scale);
    out[2].0[q] = Lane4(f32x4_convert_i32x4(ch[2])).mul(scale);
    out[3].0[q] = Lane4(f32x4_convert_i32x4(ch[3])).mul(scale);
    true
}

/// Host replay of [`cube_pot_level_linear_valid_into`] over validated face pixels.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_pot_level_linear_valid_into(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    y_flipped: bool,
    state: &SamplerState,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (ss, ts) = (
        *ss,
        if y_flipped {
            Lane4::splat_f32(1.0).sub(*ts)
        } else {
            *ts
        },
    );
    let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
        return false;
    };
    sample_u8_linear_pot_quad_into(pixels, w as usize, h, ss, ts, ws, wt, out, q);
    true
}

/// Samples one POT RGBA8 cube face level straight into `out`, false when it does not fit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_pot_level_quad_into(
    level: &MipLevel,
    state: &SamplerState,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some((pixels, w, h)) = cube_pot_level(level) else {
        return false;
    };
    cube_pot_level_linear_valid_into(pixels, w, h, level.y_flipped(), state, ss, ts, out, q)
}

/// Samples one POT RGBA8 cube face level with nearest filtering straight into `out`;
/// false when the level is not POT RGBA8 or a coordinate leaves the fast tap range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_pot_level_nearest_quad_into(
    level: &MipLevel,
    state: &SamplerState,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some((pixels, w, h)) = cube_pot_level(level) else {
        return false;
    };
    let (ss, ts) = (*ss, flip_v_lanes(level, *ts));
    let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
        return false;
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let fx = ss.mul(Lane4::splat_f32(w as f32)).floor();
        let fy = ts.mul(Lane4::splat_f32(h as f32)).floor();
        let limit = Lane4::splat_f32(1e9);
        if !fx.abs().lt(limit).and(fy.abs().lt(limit)).mask_all() {
            return false;
        }
        let xs = nearest_axis_fast(ws, fx);
        let ys = nearest_axis_fast(wt, fy);
        let idx = tap_array(v128_or(i32x4_shl(ys, w.trailing_zeros()), xs));
        let mask = pixels.len() - 1;
        let words = [
            u32::from_le_bytes(pixels[idx[0] & mask]),
            u32::from_le_bytes(pixels[idx[1] & mask]),
            u32::from_le_bytes(pixels[idx[2] & mask]),
            u32::from_le_bytes(pixels[idx[3] & mask]),
        ];
        let scale = Lane4::splat_f32(INV_255);
        write_quad_into(out, q, rgba8_words_to_f32(words, scale));
        true
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let color = sample_u8_nearest_quad(
            pixels,
            w as usize,
            ws.axis(),
            wt.axis(),
            ss.to_f32s(),
            ts.to_f32s(),
            w,
            h,
        );
        write_quad_into(out, q, color);
        true
    }
}

/// One POT RGBA8 cube level with `filter`, writing quad `q` into `out`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn cube_pot_level_filtered_into(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    match filter {
        FilterMode::Linear => cube_pot_level_quad_into(level, state, ss, ts, out, q),
        FilterMode::Nearest => cube_pot_level_nearest_quad_into(level, state, ss, ts, out, q),
    }
}

/// Same-face cube POT RGBA8 sampling on the level kernels for every mip filter and equal
/// min/mag filters, with the per-level format and wrap checks done once per quad. False
/// when the window is not POT RGBA8, the filters differ or a level leaves the fast range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_face_pot_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (w, h) = dims;
    if w == 0 || h == 0 || !w.is_power_of_two() || !h.is_power_of_two() {
        return false;
    }
    let Some(first) = window.first() else {
        return false;
    };
    if state.min_filter != state.mag_filter {
        return false;
    }
    let filter = state.min_filter;
    let single = state.mip_filter == MipFilterMode::None || window.len() <= 1;
    if single {
        return cube_pot_level_filtered_into(first, state, filter, &ss, &ts, out, q);
    }
    let max = window.len() - 1;
    let lod = state.implicit_lod(ss, ts, w, h);
    let (lo, hi, frac) = mip_levels(lod, state.mip_filter, max);
    let Some(low) = window.get(lo) else {
        return false;
    };
    if lo == hi {
        return cube_pot_level_filtered_into(low, state, filter, &ss, &ts, out, q);
    }
    let Some(high) = window.get(hi) else {
        return false;
    };
    if !cube_pot_level_filtered_into(low, state, filter, &ss, &ts, out, q) {
        return false;
    }
    let a = quad_color(out, q);
    if !cube_pot_level_filtered_into(high, state, filter, &ss, &ts, out, q) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), Lane4::splat_f32(frac));
    true
}

/// Same-face fallback dispatch for non-linear filters and non-POT or mixed-format levels.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_face_quad_fallback_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let single = state.mip_filter == MipFilterMode::None || window.len() <= 1;
    if !window.iter().any(|l| l.is_srgb()) {
        if single {
            // Both filters equal is the only case one kernel can serve; `rho` picks per lane.
            if state.min_filter == state.mag_filter {
                if let Some(level) = window.first() {
                    if let Some(level) = any_fast_level(level, state) {
                        fast_level_color_into(&level, state.mag_filter, ss, ts, out, q);
                        return;
                    }
                }
            }
        } else if sample_cube_mip_u8_into(window, dims, state, ss, ts, out, q) {
            return;
        }
    }
    sample_cube_face_quad_slow_into(window, dims, state, ss, ts, out, q);
}

/// One cube quad's mipmapped RGBA8 sample; false when a level needs the general path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_mip_u8_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (w, h) = dims;
    let max = window.len().saturating_sub(1);
    let lod = state.implicit_lod(ss, ts, w, h);
    let (lo, hi, frac) = mip_levels(lod, state.mip_filter, max);
    let filter = if !lod.is_finite() || lod <= 0.0 {
        state.mag_filter
    } else {
        state.min_filter
    };
    let (Some(low), Some(high)) = (window.get(lo), window.get(hi)) else {
        return false;
    };
    let Some(low) = any_fast_level(low, state) else {
        return false;
    };
    if lo == hi {
        fast_level_color_into(&low, filter, ss, ts, out, q);
        return true;
    }
    let Some(high) = any_fast_level(high, state) else {
        return false;
    };
    blend_quad_two_levels_lane(&low, &high, filter, ss, ts, Lane4::splat_f32(frac), out, q);
    true
}

/// One Rgba32F cube face level quad on the plain-wrap F32 kernels; false for other storage,
/// non-plain wraps or taps outside the fast range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_f32_level_into(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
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
    if count == 0 || pixels.len() != count {
        return false;
    }
    let rs = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    if !plain_float_rule(rs) || !plain_float_rule(rt) {
        return false;
    }
    let v = flip_v_lanes(level, *t);
    let last = count - 1;
    let color = match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys)) = (plain_nearest_taps(rs, *s), plain_nearest_taps(rt, v))
            else {
                return false;
            };
            let idx = row_offset_taps(xs, ys, w as usize);
            f32_nearest_quad_at(pixels, idx, last)
        }
        FilterMode::Linear => {
            let (Some(x), Some(y)) = (plain_fast_taps(rs, *s), plain_fast_taps(rt, v)) else {
                return false;
            };
            let p00 = row_offset_taps(x.0, y.0, w as usize);
            let p10 = row_offset_taps(x.1, y.0, w as usize);
            let p01 = row_offset_taps(x.0, y.1, w as usize);
            let p11 = row_offset_taps(x.1, y.1, w as usize);
            f32_linear_quad_at(pixels, p00, p10, p01, p11, x.2, y.2, last)
        }
    };
    write_quad_into(out, q, color);
    true
}

/// One POT RGBA8 cube face level, dispatching the filter once for the single-level path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_pot_level_into(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    match filter {
        FilterMode::Linear => cube_pot_level_quad_into(level, state, s, t, out, q),
        FilterMode::Nearest => cube_pot_level_nearest_quad_into(level, state, s, t, out, q),
    }
}

/// One POT RGBA8 cube face level pair at an explicit LOD, blending when `high_level` is
/// present and the fraction is non-zero. False when a level leaves the fast range.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_pot_lod_into(
    low_level: &MipLevel,
    high_level: Option<&MipLevel>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let sample = |level: &MipLevel, out: &mut [Lane16; 4]| match filter {
        FilterMode::Linear => cube_pot_level_quad_into(level, state, s, t, out, q),
        FilterMode::Nearest => cube_pot_level_nearest_quad_into(level, state, s, t, out, q),
    };
    if !sample(low_level, out) {
        return false;
    }
    let Some(high_level) = high_level else {
        return true;
    };
    if frac.eq(Lane4::zero()).mask_all() {
        return true;
    }
    let a = quad_color(out, q);
    if !sample(high_level, out) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// One Rgba32F cube face level pair at an explicit LOD, blending the two levels.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_f32_lod_into(
    low_level: &MipLevel,
    high_level: Option<&MipLevel>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if !sample_cube_f32_level_into(low_level, state, filter, s, t, out, q) {
        return false;
    }
    let Some(high_level) = high_level else {
        return true;
    };
    let a = quad_color(out, q);
    if !sample_cube_f32_level_into(high_level, state, filter, s, t, out, q) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// Same-face fallback for non-POT storage, mixed formats and F16; outlined so the POT RGBA8
/// and F32 level kernels keep a small frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_face_lod_fallback_into(
    window: &[MipLevel],
    low_level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    lo: usize,
    hi: usize,
    frac: &Lane4,
    frac_zero: bool,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let high_level = if hi == lo { None } else { window.get(hi) };
    if let Some(low) = any_fast_u8_level(low_level, state) {
        if hi == lo || frac_zero {
            return cube_u8_levels_into(&low, None, filter, s, t, frac, out, q);
        }
        let Some(high) = high_level.and_then(|l| any_fast_u8_level(l, state)) else {
            return false;
        };
        return cube_u8_levels_into(&low, Some(&high), filter, s, t, frac, out, q);
    }
    let Some(high_level) = high_level else {
        return cube_f16_levels_into(low_level, None, state, filter, s, t, frac, out, q);
    };
    cube_f16_levels_into(
        low_level,
        Some(high_level),
        state,
        filter,
        s,
        t,
        frac,
        out,
        q,
    )
}

/// One same-face cube quad at a per-lane explicit LOD on the RGBA8, F32 and F16 kernels;
/// false when the lanes disagree on the level pair or storage needs the general path. The
/// `s`/`t`/`lod` lanes arrive by reference so the caller carries no vectors across the call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_face_lod_into(
    window: &[MipLevel],
    state: &SamplerState,
    s: &Lane4,
    t: &Lane4,
    lod: &Lane16,
    q: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let max = window.len().saturating_sub(1);
    let lod = lod.0[q & 3];
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let half = Lane4::splat_f32(0.5);
    // `sample_face_lod` maps a non-finite LOD to 0 and clamps to `>= 0` before selecting.
    let finite = lod.sub(lod).eq(zero);
    let clamped0 = lod
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        .max(zero);
    let clamped0 = Lane4::select(finite, clamped0, zero);
    let mag_mask = clamped0.le(zero).bitmask();
    if mag_mask != 0 && mag_mask != 0xF {
        // A quad that straddles `lod == 0` mixes both filters per lane.
        return false;
    }
    let mag_all = mag_mask == 0xF;
    let clamped = clamped0.min(Lane4::splat_f32(max as f32));
    let (lo, hi, frac, frac_zero) = match state.mip_filter {
        // `lod <= 0` (or a non-finite one) selects the mag filter at level 0, unblended.
        _ if mag_all => (0, 0, zero, true),
        MipFilterMode::None => (0, 0, zero, true),
        MipFilterMode::Nearest => {
            let t0 = clamped.trunc();
            let f = clamped.sub(t0);
            let idx = t0.add(Lane4::select(f.ge(half), one, zero));
            let idx0 = level_index_of(idx, max);
            if !idx.eq(Lane4::splat_f32(idx0 as f32)).mask_all() {
                return false;
            }
            (idx0, idx0, zero, true)
        }
        MipFilterMode::Linear => {
            let fl = clamped.floor();
            let lo0 = level_index_of(fl, max);
            let lo_lane = Lane4::splat_f32(lo0 as f32);
            if !fl.eq(lo_lane).mask_all() {
                return false;
            }
            let frac_zero = clamped.eq(lo_lane).mask_all();
            let frac = if frac_zero {
                zero
            } else {
                clamped.sub(lo_lane)
            };
            (lo0, (lo0 + 1).min(max), frac, frac_zero)
        }
    };
    let filter = if mag_all {
        state.mag_filter
    } else {
        state.min_filter
    };
    let Some(low_level) = window.get(lo) else {
        return false;
    };
    // POT RGBA8 and F32 levels run straight on their level kernels; the runtime tables keep
    // the helpers out of this frame and out of each other's way.
    type CubeLevelFastFn =
        fn(&MipLevel, &SamplerState, FilterMode, &Lane4, &Lane4, &mut [Lane16; 4], usize) -> bool;
    static CUBE_LEVEL_FAST: [CubeLevelFastFn; 2] =
        [sample_cube_pot_level_into, sample_cube_f32_level_into];
    type CubeLodFastFn = fn(
        &MipLevel,
        Option<&MipLevel>,
        &SamplerState,
        FilterMode,
        &Lane4,
        &Lane4,
        &Lane4,
        &mut [Lane16; 4],
        usize,
    ) -> bool;
    static CUBE_LOD_FAST: [CubeLodFastFn; 2] = [sample_cube_pot_lod_into, sample_cube_f32_lod_into];
    let fast = if matches!(&low_level.data, TexelData::F32(_)) {
        1
    } else if matches!(&low_level.data, TexelData::U8(_))
        && low_level.width.is_power_of_two()
        && low_level.height.is_power_of_two()
        && !low_level.is_srgb()
        && !low_level.format.is_u8_integer()
    {
        0
    } else {
        2
    };
    if fast == 0 && frac_zero {
        if let TexelData::U8(bytes) = &low_level.data {
            let count = (low_level.width as usize).saturating_mul(low_level.height as usize);
            if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                let ok = match filter {
                    FilterMode::Linear => cube_pot_level_linear_valid_into(
                        pixels,
                        low_level.width,
                        low_level.height,
                        low_level.y_flipped(),
                        state,
                        s,
                        t,
                        out,
                        q,
                    ),
                    FilterMode::Nearest => {
                        CUBE_LEVEL_FAST[0](low_level, state, filter, s, t, out, q)
                    }
                };
                if ok {
                    return true;
                }
            }
        }
    } else if fast < 2 && frac_zero {
        if CUBE_LEVEL_FAST[fast](low_level, state, filter, s, t, out, q) {
            // A finite negative-zero low lane blends to +0 with a non-negative high texel
            // under `a + (b - a) * 0`, so only that rare case keeps the two-level blend.
            if fast == 1 && quad_has_neg_zero(out, q) {
                let high_level = if hi == lo { None } else { window.get(hi) };
                if CUBE_LOD_FAST[1](low_level, high_level, state, filter, s, t, &zero, out, q) {
                    return true;
                }
            } else {
                return true;
            }
        }
    } else if fast < 2 {
        let high_level = if hi == lo { None } else { window.get(hi) };
        if CUBE_LOD_FAST[fast](low_level, high_level, state, filter, s, t, &frac, out, q) {
            return true;
        }
    }
    sample_cube_face_lod_fallback_into(
        window, low_level, state, filter, s, t, lo, hi, &frac, frac_zero, out, q,
    )
}

/// Samples one U8 cube level, or blends its low/high pair, into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_u8_levels_into(
    low: &FastLevel<'_>,
    high: Option<&FastLevel<'_>>,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    fast_level_color_into(low, filter, *s, *t, out, q);
    let Some(high) = high else {
        return true;
    };
    let a = quad_color(out, q);
    fast_level_color_into(high, filter, *s, *t, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// Samples one Rgba16F cube level, or blends its low/high pair, into `out[q]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_f16_levels_into(
    low_level: &MipLevel,
    high_level: Option<&MipLevel>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane4,
    t: &Lane4,
    frac: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if !cube_f16_level_quad_into(low_level, state, filter, s, t, out, q) {
        return false;
    }
    let Some(high_level) = high_level else {
        return true;
    };
    let a = quad_color(out, q);
    if !cube_f16_level_quad_into(high_level, state, filter, s, t, out, q) {
        return false;
    }
    write_lerp_into(out, q, a, quad_color(out, q), *frac);
    true
}

/// One Rgba16F cube face level quad on the F16 quad kernel; false for other storage.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn cube_f16_level_quad_into(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    ss: &Lane4,
    ts: &Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let ts = flip_v_lanes(level, *ts);
    let Some(level) = f16_level(level, state) else {
        return false;
    };
    let w = level.w as usize;
    let count = w.saturating_mul(level.h as usize);
    if count == 0 {
        return false;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if filter == FilterMode::Linear {
        if let (Some((xr, xb)), Some((yr, yb))) =
            (plain_axis_wrap(level.ws), plain_axis_wrap(level.wt))
        {
            if let Some((x, y)) = fast_taps_pot_pair_dyn(xb, yb, xr, yr, *ss, ts) {
                let wv = i32x4_splat(w as i32);
                let p00 = i32x4_add(i32x4_mul(y.0, wv), x.0);
                let p10 = i32x4_add(i32x4_mul(y.0, wv), x.1);
                let p01 = i32x4_add(i32x4_mul(y.1, wv), x.0);
                let p11 = i32x4_add(i32x4_mul(y.1, wv), x.1);
                if sample_f16_linear_plain_quad(
                    level.pixels,
                    p00,
                    p10,
                    p01,
                    p11,
                    x.2,
                    y.2,
                    count - 1,
                    out,
                    q,
                ) {
                    return true;
                }
            }
        }
    }
    let shift = level.w.trailing_zeros();
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    sample_f16_level_quad_into(
        level.pixels,
        count,
        w,
        level.pot,
        shift,
        rs,
        rt,
        filter,
        *ss,
        ts,
        out,
        q,
    )
}

/// Cold same-face fallback after the fast path declined; reprojects from the batch lanes
/// so the caller keeps no vector values live across the fast-path call.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_lod_fallback_into(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let xs = x.0[q].to_f32s();
    let ys = y.0[q].to_f32s();
    let zs = z.0[q].to_f32s();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    let ls = lod.0[q].to_f32s();
    let color = sample_cube_lod_from_lanes(tex, state, faces, ss, ts, ls);
    write_quad_into(out, q, color);
}

/// Cross-face explicit-LOD cube quad: samples each distinct face through the same-face
/// kernel and keeps each lane's face result.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_lod_into(
    tex: &Texture,
    state: &SamplerState,
    face: Lane4,
    s: &Lane4,
    t: &Lane4,
    lod: &Lane16,
    q: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut acc0 = Lane4::zero();
    let mut acc1 = Lane4::zero();
    let mut acc2 = Lane4::zero();
    let mut acc3 = Lane4::zero();
    for f in 0..6usize {
        let mask = face.eq(Lane4::splat_f32(f as f32));
        if !mask.mask_any() {
            continue;
        }
        let Some(window) = tex.level_window_slice(f, state) else {
            return false;
        };
        if !sample_cube_face_lod_into(window, state, s, t, lod, q, out) {
            return false;
        }
        let sampled = quad_color(out, q);
        acc0 = Lane4::select(mask, sampled[0], acc0);
        acc1 = Lane4::select(mask, sampled[1], acc1);
        acc2 = Lane4::select(mask, sampled[2], acc2);
        acc3 = Lane4::select(mask, sampled[3], acc3);
    }
    write_quad_into(out, q, [acc0, acc1, acc2, acc3]);
    true
}

/// Cold same-face fallback for non-POT storage or mixed filters.
#[cold]
#[inline(never)]
pub(super) fn sample_cube_face_quad_slow_into(
    window: &[MipLevel],
    dims: (u32, u32),
    state: &SamplerState,
    ss: Lane4,
    ts: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let color = sample_cube_face_quad(window, dims, state, ss.to_f32s(), ts.to_f32s());
    write_quad_into(out, q, color);
}

/// Base-level filter plan for a cross-face cube quad, outlined so the vector rho and
/// `exp2` stay out of the lane loop's frame.
#[inline(never)]
pub(super) fn sample_cube_cross_filters(
    state: &SamplerState,
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
) -> [FilterMode; 4] {
    let mag = state.mag_rho();
    quad_rho(*ss, *ts, w, h).map(|r| {
        if r > mag {
            state.min_filter
        } else {
            state.mag_filter
        }
    })
}

/// Per-lane clamped LODs for a cross-face cube quad, outlined for the same reason.
#[inline(never)]
pub(super) fn sample_cube_cross_lods(
    state: &SamplerState,
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
    add_bias: bool,
) -> [f32; 4] {
    let s_lane = Lane4::from_f32s(ss[0], ss[1], ss[2], ss[3]);
    let t_lane = Lane4::from_f32s(ts[0], ts[1], ts[2], ts[3]);
    quad_lod(s_lane, t_lane, w, h).to_f32s().map(|l| {
        if add_bias {
            state.clamp_lod(l + state.lod_bias)
        } else {
            state.clamp_lod(l)
        }
    })
}

/// Cross-face cube base-level quad, writing each lane through the outlined lane helper.
#[inline(never)]
pub(super) fn sample_cube_cross_base_quad(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
) -> [Lane4; 4] {
    let filters = if state.min_filter == state.mag_filter {
        [state.mag_filter; 4]
    } else {
        let (w, h) = tex.sampled_base_dims(0, state);
        sample_cube_cross_filters(state, ss, ts, w, h)
    };
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let lane = lane & 3;
        sample_cube_cross_base_lane(
            tex,
            state,
            faces[lane],
            ss[lane],
            ts[lane],
            filters[lane],
            &mut out,
            lane,
        );
    }
    lanes_from(out)
}

/// Cross-face cube explicit-LOD quad, writing each lane through the outlined lane helper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_lod_quad(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
    w: u32,
    h: u32,
    add_bias: bool,
) -> [Lane4; 4] {
    let ls = sample_cube_cross_lods(state, ss, ts, w, h, add_bias);
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        let lane = lane & 3;
        sample_cube_cross_lod_lane(
            tex,
            state,
            faces[lane],
            ss[lane],
            ts[lane],
            ls[lane],
            &mut out,
            lane,
        );
    }
    lanes_from(out)
}

/// One lane of the cross-face cube base-level fallback, outlined so the four-lane loop
/// keeps no texel results in XMM registers.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_base_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    filter: FilterMode,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = match tex
        .level_window(face, state)
        .and_then(|(window, _)| window.first())
    {
        Some(level) => sample_level(
            level,
            s,
            flip_v_scalar(level, t),
            filter,
            state.wrap_s,
            state.wrap_t,
        ),
        None => [0.0, 0.0, 0.0, 1.0],
    };
    let lane = lane & 3;
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// One lane of the cross-face cube explicit-LOD fallback, outlined for the same reason.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    lod: f32,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = tex.sample_face_lod(face, s, t, lod, state);
    let lane = lane & 3;
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Per-lane `sample_face_lod` body, outlined so `sample_lanes_lod` stays a thin wrapper.
#[inline(never)]
pub(super) fn sample_lanes_lod_impl(
    tex: &Texture,
    us: [f32; 4],
    vs: [f32; 4],
    lod: [f32; 4],
    state: &SamplerState,
) -> [Lane4; 4] {
    let ls = lod.map(|l| state.clamp_lod(l));
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_lanes_lod_lane(tex, state, 0, us[lane], vs[lane], ls[lane], &mut out, lane);
    }
    lanes_from(out)
}

/// One lane of `sample_lanes_lod`, outlined so the four-lane loop keeps no results in XMMs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_lanes_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: f32,
    t: f32,
    lod: f32,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let c = tex.sample_face_lod(face, s, t, lod, state);
    let lane = lane & 3;
    for (dst, src) in out.iter_mut().zip(c) {
        dst[lane] = src;
    }
}

/// Per-lane projection arrays of one cube quad on the scalar face table.
#[inline(always)]
fn cube_scalar_lanes(x: Lane4, y: Lane4, z: Lane4) -> ([usize; 4], [f32; 4], [f32; 4]) {
    let xs = x.to_f32s();
    let ys = y.to_f32s();
    let zs = z.to_f32s();
    let mut faces = [0usize; 4];
    let mut ss = [0.0f32; 4];
    let mut ts = [0.0f32; 4];
    for lane in 0..4 {
        let (face, s, t) = cube_face(xs[lane], ys[lane], zs[lane]);
        faces[lane] = face;
        ss[lane] = s;
        ts[lane] = t;
    }
    (faces, ss, ts)
}

/// Cross-face and degenerate cube quads without a mip filter: scalar projection and the
/// per-lane base sample. Cold: same-face quads take the fast path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_base_into(
    tex: &Texture,
    state: &SamplerState,
    x: Lane4,
    y: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (faces, ss, ts) = cube_scalar_lanes(x, y, z);
    let color = sample_cube_cross_base_quad(tex, state, &faces, &ss, &ts);
    write_quad_into(out, q, color);
}

/// Cross-face and degenerate cube quads with a mip filter: scalar projection and the
/// per-lane LOD reference. Cold: same-face quads take the fast path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_cross_lod_into_implicit(
    tex: &Texture,
    state: &SamplerState,
    x: Lane4,
    y: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (faces, ss, ts) = cube_scalar_lanes(x, y, z);
    let (w, h) = tex.sampled_base_dims(0, state);
    let color = sample_cube_cross_lod_quad(tex, state, &faces, &ss, &ts, w, h, true);
    write_quad_into(out, q, color);
}

/// Samples one level for all four lanes, dispatching once on the texel storage type.
#[inline(never)]
pub(super) fn sample_level_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    if level.width == 0 || level.height == 0 {
        return [Lane4::zero(); 4];
    }
    // sRGB decoding happens per texel in `fetch_texel`, so it cannot use the U8 kernels.
    if level.is_srgb() {
        return sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t);
    }
    if let TexelData::U8(bytes) = &level.data {
        if !level.format.is_u8_integer() {
            let vs = flip_v_us(level, vs);
            return sample_level_u8_quad(
                bytes,
                level.width,
                level.height,
                us,
                vs,
                filter,
                wrap_s,
                wrap_t,
            );
        }
    }
    // Packed levels keep the batch's TMU kernels per quad, so a batch and its reference
    // agree bit for bit; only sRGB and f32 storage keep the per-texel decode.
    if let Some(packed) = packed_level(level, wrap_s, wrap_t) {
        let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
        let v = flip_v_lanes(level, Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]));
        return packed.color(filter, u, v);
    }
    sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t)
}

/// Lane-taking sibling of [`sample_level_quad`], so callers without a `[f32; 4]` pair
/// keep no stack arrays.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_lanes(
    level: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    if level.width == 0 || level.height == 0 {
        return [Lane4::zero(); 4];
    }
    if level.is_srgb() {
        return sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t);
    }
    if let TexelData::U8(bytes) = &level.data {
        if !level.format.is_u8_integer() {
            let vs = flip_v_us(level, vs);
            return sample_level_u8_quad(
                bytes,
                level.width,
                level.height,
                us,
                vs,
                filter,
                wrap_s,
                wrap_t,
            );
        }
    }
    let vs_packed = flip_v_us(level, vs);
    if let Some(color) = packed_level_color_usvs(level, &us, &vs_packed, filter, wrap_s, wrap_t) {
        return color;
    }
    sample_level_float_quad(level, us, vs, filter, wrap_s, wrap_t)
}

/// `sample_level_lanes` writing quad `q` straight into `out`, so callers keep no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_lanes_into(
    level: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    if level.width == 0 || level.height == 0 {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    if level.is_srgb() {
        sample_level_float_quad_into(level, &us, &vs, filter, wrap_s, wrap_t, out, q);
        return;
    }
    if let TexelData::U8(bytes) = &level.data {
        if !level.format.is_u8_integer() {
            let vs = flip_v_us(level, vs);
            sample_level_u8_quad_into(
                bytes,
                level.width,
                level.height,
                &us,
                &vs,
                filter,
                wrap_s,
                wrap_t,
                out,
                q,
            );
            return;
        }
    }
    let vs_packed = flip_v_us(level, vs);
    if packed_level_color_into_usvs(level, &us, &vs_packed, filter, wrap_s, wrap_t, out, q) {
        return;
    }
    sample_level_float_quad_into(level, &us, &vs, filter, wrap_s, wrap_t, out, q);
}

/// Two-level blend of [`sample_level_lanes`] for an explicit-LOD quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_lanes_blend(
    low: &MipLevel,
    high: &MipLevel,
    u: Lane4,
    v: Lane4,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    f: Lane4,
) -> [Lane4; 4] {
    let a = sample_level_lanes(low, u, v, filter, wrap_s, wrap_t);
    let b = sample_level_lanes(high, u, v, filter, wrap_s, wrap_t);
    [
        a[0].add(b[0].sub(a[0]).mul(f)),
        a[1].add(b[1].sub(a[1]).mul(f)),
        a[2].add(b[2].sub(a[2]).mul(f)),
        a[3].add(b[3].sub(a[3]).mul(f)),
    ]
}

/// One lane of [`sample_level_float_quad`], writing its channels into `out[channel][lane]`
/// so the caller keeps no lane vectors live across the scalar sample.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_float_lane_scalar_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let c = sample_level(
        level,
        us[lane],
        flip_v_scalar(level, vs[lane]),
        filter,
        wrap_s,
        wrap_t,
    );
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// One lane of [`sample_level_float_quad_into`], writing straight into quad `q` of `out`
/// so the caller keeps no lane vectors live across the scalar sample.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_float_lane_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let c = sample_level(
        level,
        us[lane],
        flip_v_scalar(level, vs[lane]),
        filter,
        wrap_s,
        wrap_t,
    );
    write_lane_into(out, q, lane, c);
}

/// Float-storage sibling of the U8 quad path, out of line so the mip dispatcher does not
/// repeat its four scalar lanes at every call site.
#[inline(never)]
pub(super) fn sample_level_float_quad(
    level: &MipLevel,
    us: [f32; 4],
    vs: [f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [Lane4; 4] {
    let mut out = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_float_lane_scalar_into(
            level, &us, &vs, filter, wrap_s, wrap_t, &mut out, lane,
        );
    }
    lanes_from(out)
}

/// `sample_level_float_quad` writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level_float_quad_into(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) {
    for lane in 0..4 {
        sample_level_float_lane_into(level, us, vs, filter, wrap_s, wrap_t, out, q, lane);
    }
}
