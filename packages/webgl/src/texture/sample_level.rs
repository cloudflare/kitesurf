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

/// Writes one lane's four channels into `out[channel][lane]`.
#[inline(always)]
fn write_lane_scalar_into(out: &mut [[f32; 4]; 4], lane: usize, c: [f32; 4]) {
    let lane = lane & 3;
    for (dst, src) in out.iter_mut().zip(c) {
        dst[lane] = src;
    }
}

/// Samples one lane of a level at scalar coordinates, flipped for top-down storage.
#[inline(always)]
fn sample_level_lane_scalar(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    lane: usize,
) -> [f32; 4] {
    let lane = lane & 3;
    sample_level(
        level,
        us[lane],
        flip_v_scalar(level, vs[lane]),
        filter,
        wrap_s,
        wrap_t,
    )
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
    let filter = if use_min & (1 << (lane & 3)) != 0 {
        state.min_filter
    } else {
        state.mag_filter
    };
    let c = sample_level_lane_scalar(level, us, vs, filter, state.wrap_s, state.wrap_t, lane);
    write_lane_scalar_into(out, lane, c);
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
    let use_min = quad_use_min::<false>(&us, &vs, width, height, state.mag_rho());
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
    let use_min = quad_use_min::<true>(&us, &vs, width, height, state.mag_rho());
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
    write_lane_scalar_into(out, lane, c);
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
    let vs_packed = flip_v_us(level, vs);
    if let Some(color) = packed_level_color_usvs(level, &us, &vs_packed, filter, wrap_s, wrap_t) {
        return color;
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
    sample_level_quad(level, u.to_f32s(), v.to_f32s(), filter, wrap_s, wrap_t)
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
    let c = sample_level_lane_scalar(level, us, vs, filter, wrap_s, wrap_t, lane);
    write_lane_scalar_into(out, lane, c);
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
    let c = sample_level_lane_scalar(level, us, vs, filter, wrap_s, wrap_t, lane);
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
