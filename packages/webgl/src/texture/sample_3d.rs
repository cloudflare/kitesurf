// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Samples one 3D level at `(s, t, r)`, with trilinear interpolation across `z`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_level(
    level: &MipLevel,
    s_bits: u32,
    t_bits: u32,
    r_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    wrap_r: WrapMode,
) -> [f32; 4] {
    let (w, h, d) = (level.width, level.height, level.depth.max(1));
    if w == 0 || h == 0 || d == 0 {
        return [0.0; 4];
    }
    let srgb = level.is_srgb();
    let fetch = |x: usize, y: usize, z: usize| {
        let idx = (z * h as usize + y) * w as usize + x;
        if srgb {
            read_level_srgb_bits(level, idx)
        } else {
            read_level_bits(level, idx)
        }
    };
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let zi = wrap_nearest_bits(r_bits, d, wrap_r);
            let (a0, a1, a2, a3) = fetch(xi, yi, zi);
            [
                f32::from_bits(a0),
                f32::from_bits(a1),
                f32::from_bits(a2),
                f32::from_bits(a3),
            ]
        }
        FilterMode::Linear => {
            let (x0, x1, fx_bits) = wrap_coord_bits(s_bits, w, wrap_s);
            let (y0, y1, fy_bits) = wrap_coord_bits(t_bits, h, wrap_t);
            let (z0, z1, fz_bits) = wrap_coord_bits(r_bits, d, wrap_r);
            let plane = |z: usize| {
                let (a0, a1, a2, a3) = fetch(x0, y0, z);
                let (b0, b1, b2, b3) = fetch(x1, y0, z);
                let (c0, c1, c2, c3) = fetch(x0, y1, z);
                let (d0, d1, d2, d3) = fetch(x1, y1, z);
                blend_layer_lane_bits(
                    a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits,
                    fy_bits,
                )
            };
            let lo = plane(z0);
            let hi = plane(z1);
            lerp_lane4(lo, hi, f32::from_bits(fz_bits)).to_f32s()
        }
    }
}

/// Exact 3D texel fetch; out-of-range reads `[0, 0, 0, 0]`.
pub(super) fn fetch_3d_texel(level: &MipLevel, x: i64, y: i64, z: i64) -> [f32; 4] {
    let (w, h, d) = (
        level.width as i64,
        level.height as i64,
        level.depth.max(1) as i64,
    );
    if x < 0 || y < 0 || z < 0 || x >= w || y >= h || z >= d {
        return [0.0; 4];
    }
    let c = read_level_texel(
        level,
        (z as usize * h as usize + y as usize) * w as usize + x as usize,
    );
    if level.is_srgb() {
        srgb_rgba(c)
    } else {
        c
    }
}

/// Samples one 3D lane straight into quad `q` of `out`, so the batch keeps no lane
/// vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_lane_into(
    tex: &Texture,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    ws: &[f32; 4],
    lods: Option<&[f32; 4]>,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let lod = lods.map_or(0.0, |v| v[lane]);
    let c = sample_3d_lane(tex, state, us[lane], vs[lane], ws[lane], lod);
    write_lane_into(out, q, lane, c);
}

/// Samples a mip window at `lod`: one level, or a blend of two under linear mip
/// filtering. `pick` samples one level at a filter mode; an empty window is the missing
/// texture result.
pub(super) fn sample_mip_chain<F>(
    window: &[MipLevel],
    state: &SamplerState,
    lod: f32,
    pick: F,
) -> [f32; 4]
where
    F: Fn(&MipLevel, FilterMode) -> [f32; 4],
{
    const MISSING: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    let Some(base) = window.first() else {
        return MISSING;
    };
    let last = window.len().saturating_sub(1);
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if l <= 0.0 {
        return pick(base, state.mag_filter);
    }
    let l = l.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => pick(base, state.min_filter),
        MipFilterMode::Nearest => match window.get(nearest_level(l, last)) {
            Some(level) => pick(level, state.min_filter),
            None => MISSING,
        },
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(last);
            let Some(lo_level) = window.get(lo) else {
                return MISSING;
            };
            let a = pick(lo_level, state.min_filter);
            match window.get((lo + 1).min(last)) {
                Some(hi_level) => lerp4(a, pick(hi_level, state.min_filter), l - lo as f32),
                None => a,
            }
        }
    }
}

/// Samples one 3D lane at explicit `lod`.
#[inline(never)]
pub(super) fn sample_3d_lane(
    tex: &Texture,
    state: &SamplerState,
    u: f32,
    v: f32,
    w: f32,
    lod: f32,
) -> [f32; 4] {
    let Some((window, _)) = tex.level_window(0, state) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let (u_bits, v_bits, w_bits) = (u.to_bits(), v.to_bits(), w.to_bits());
    let (wrap_s, wrap_t, wrap_r) = (state.wrap_s, state.wrap_t, state.wrap_r);
    sample_mip_chain(window, state, lod, |level, filter| {
        sample_3d_level(
            level, u_bits, v_bits, w_bits, filter, wrap_s, wrap_t, wrap_r,
        )
    })
}

/// Single `(level, filter)` an explicit or implicit LOD selects without a mip blend.
#[inline(always)]
pub(super) fn single_lod_plan(
    state: &SamplerState,
    lod: f32,
    max: usize,
) -> Option<(usize, FilterMode)> {
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if l <= 0.0 {
        return Some((0, state.mag_filter));
    }
    let l = l.min(max as f32);
    match state.mip_filter {
        MipFilterMode::None => Some((0, state.min_filter)),
        MipFilterMode::Nearest => Some((nearest_level(l, max), state.min_filter)),
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(max);
            let hi = (lo + 1).min(max);
            (lo == hi || l == lo as f32).then_some((lo, state.min_filter))
        }
    }
}

/// The one `(level, filter)` every active lane selects, or `None` for divergent lanes.
#[inline(never)]
pub(super) fn batch_lod_plan(
    state: &SamplerState,
    max: usize,
    lod: Option<&Lane16>,
    qm: u8,
) -> Option<(usize, FilterMode)> {
    let Some(l) = lod else {
        return single_lod_plan(state, 0.0, max);
    };
    let mut plan = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        for value in l.0[q].to_f32s() {
            let p = single_lod_plan(state, value, max)?;
            match plan {
                Some(prev) if prev != p => return None,
                _ => plan = Some(p),
            }
        }
    }
    plan
}

/// Bilinear taps for one 3D axis, using the plain POT bound kernel when the rule allows.
#[inline(always)]
fn axis_taps(rule: TapRule, c: Lane4, pot: bool) -> Option<QuadAxis> {
    match plain_tap_rule(rule) {
        Some((repeat, bound)) if pot => fast_taps_plain_bound(c, bound, repeat),
        _ => fast_taps_rule(rule, c),
    }
}

/// Batched 3D RGBA8 path: resolves the level window, storage and wrap rules once per batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_batch_fast(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    w: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some((window, _)) = tex.level_window(0, state) else {
        return false;
    };
    let max = window.len().saturating_sub(1);
    let Some((idx, filter)) = batch_lod_plan(state, max, lod, qm) else {
        return false;
    };
    let Some(level) = window.get(idx) else {
        return false;
    };
    let Some(pixels) = level_rgba8_pixels(level) else {
        return false;
    };
    let (lw, lh, ld) = (level.width, level.height, level.depth.max(1));
    let (rs, rt, rr) = (
        TapRule::from_axis(axis_wrap(lw, state.wrap_s)),
        TapRule::from_axis(axis_wrap(lh, state.wrap_t)),
        TapRule::from_axis(axis_wrap(ld, state.wrap_r)),
    );
    let pot = lw.is_power_of_two() && lh.is_power_of_two() && ld.is_power_of_two();
    let wu = lw as usize;
    let plane_stride = wu.saturating_mul(lh as usize);
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let fetch = |raw: usize| {
        let idx = if pot { raw & bound } else { raw.min(bound) };
        Lane4::from_u8x4(pixels[idx]).mul(scale)
    };
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (uq, vq, zq) = (u.0[q], v.0[q], w.0[q]);
        let mut px = [Lane4::zero(); 4];
        match filter {
            FilterMode::Nearest => {
                let (Some(xs), Some(ys), Some(zs)) = (
                    nearest_rule_4(rs, uq),
                    nearest_rule_4(rt, vq),
                    nearest_rule_4(rr, zq),
                ) else {
                    return false;
                };
                let (xs, ys, zs) = (tap_array(xs), tap_array(ys), tap_array(zs));
                for l in 0..4 {
                    px[l] = fetch(zs[l] * plane_stride + ys[l] * wu + xs[l]);
                }
            }
            FilterMode::Linear => {
                let (Some(x), Some(y), Some(zt)) = (
                    axis_taps(rs, uq, pot),
                    axis_taps(rt, vq, pot),
                    axis_taps(rr, zq, pot),
                ) else {
                    return false;
                };
                let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2.to_f32s());
                let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2.to_f32s());
                let (z0, z1, fz) = (tap_array(zt.0), tap_array(zt.1), zt.2.to_f32s());
                for l in 0..4 {
                    let (z0b, z1b) = (z0[l] * plane_stride, z1[l] * plane_stride);
                    let (y0b, y1b) = (y0[l] * wu, y1[l] * wu);
                    let lo = blend_rgba(
                        fetch(z0b + y0b + x0[l]),
                        fetch(z0b + y0b + x1[l]),
                        fetch(z0b + y1b + x0[l]),
                        fetch(z0b + y1b + x1[l]),
                        fx[l],
                        fy[l],
                    );
                    let hi = blend_rgba(
                        fetch(z1b + y0b + x0[l]),
                        fetch(z1b + y0b + x1[l]),
                        fetch(z1b + y1b + x0[l]),
                        fetch(z1b + y1b + x1[l]),
                        fx[l],
                        fy[l],
                    );
                    px[l] = lerp_lane4_splat(lo, hi, Lane4::splat_f32(fz[l]));
                }
            }
        }
        write_quad_into(out, q, Lane4::transpose4(px));
    }
    true
}

/// Cold per-lane 3D fallback for mip blends, sRGB, float storage and huge coordinates.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_batch_scalar(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    w: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let us = u.0[q].to_f32s();
        let vs = v.0[q].to_f32s();
        let ws = w.0[q].to_f32s();
        let lods = lod.map(|l| l.0[q].to_f32s());
        for lane in 0..4 {
            sample_3d_lane_into(tex, state, &us, &vs, &ws, lods.as_ref(), out, q, lane);
        }
    }
}
