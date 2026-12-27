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
    let Some(base) = window.first() else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let last = window.len().saturating_sub(1);
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    let (wrap_s, wrap_t, wrap_r) = (state.wrap_s, state.wrap_t, state.wrap_r);
    let (u_bits, v_bits, w_bits) = (u.to_bits(), v.to_bits(), w.to_bits());
    if l <= 0.0 {
        return sample_3d_level(
            base,
            u_bits,
            v_bits,
            w_bits,
            state.mag_filter,
            wrap_s,
            wrap_t,
            wrap_r,
        );
    }
    let l = l.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_3d_level(
            base,
            u_bits,
            v_bits,
            w_bits,
            state.min_filter,
            wrap_s,
            wrap_t,
            wrap_r,
        ),
        MipFilterMode::Nearest => {
            let idx = nearest_level(l, last);
            let Some(level) = window.get(idx) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            sample_3d_level(
                level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            )
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(last);
            let hi = (lo + 1).min(last);
            let Some(lo_level) = window.get(lo) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            let a = sample_3d_level(
                lo_level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            );
            let Some(hi_level) = window.get(hi) else {
                return a;
            };
            let b = sample_3d_level(
                hi_level,
                u_bits,
                v_bits,
                w_bits,
                state.min_filter,
                wrap_s,
                wrap_t,
                wrap_r,
            );
            lerp4(a, b, l - lo as f32)
        }
    }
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

/// Loads one RGBA8 3D texel, masking POT indices and clamping NPOT ones to the slice.
#[inline(always)]
pub(super) fn fetch_3d_u8<const POT: bool>(
    pixels: &[[u8; 4]],
    raw: usize,
    bound: usize,
    scale: Lane4,
) -> Lane4 {
    let idx = if POT { raw & bound } else { raw.min(bound) };
    Lane4::from_u8x4(pixels[idx]).mul(scale)
}

/// Nearest 3D texel for one lane from resolved tap vectors.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_nearest_lane<const L: usize, const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xs: Tap4,
    ys: Tap4,
    zs: Tap4,
    bound: usize,
    scale: Lane4,
) -> Lane4 {
    let x = tap_lane::<L>(xs);
    let y = tap_lane::<L>(ys);
    let z = tap_lane::<L>(zs);
    let raw = if POT {
        ((z << plane_shift) | (y << w_shift)) + x
    } else {
        z * plane_stride + y * w + x
    };
    fetch_3d_u8::<POT>(pixels, raw, bound, scale)
}

/// Writes one nearest 3D quad from resolved tap vectors, with explicit lanes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_nearest_blend_into<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xs: Tap4,
    ys: Tap4,
    zs: Tap4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pixels.is_empty() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let p0 = sample_3d_nearest_lane::<0, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p1 = sample_3d_nearest_lane::<1, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p2 = sample_3d_nearest_lane::<2, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    let p3 = sample_3d_nearest_lane::<3, POT>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        xs,
        ys,
        zs,
        bound,
        scale,
    );
    write_quad_into(out, q, Lane4::transpose4([p0, p1, p2, p3]));
}

/// One channel of a 2D bilinear blend on a shared-corner plane, across the four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_plane_channel<const L: usize>(
    c00: Lane4,
    c10: Lane4,
    c01: Lane4,
    c11: Lane4,
    fx: Lane4,
    fy: Lane4,
) -> Lane4 {
    let c00 = splat_lane4(c00, L);
    let c10 = splat_lane4(c10, L);
    let c01 = splat_lane4(c01, L);
    let c11 = splat_lane4(c11, L);
    let top = c00.add(c10.sub(c00).mul(fx));
    let bot = c01.add(c11.sub(c01).mul(fx));
    top.add(bot.sub(top).mul(fy))
}

/// Shared-corner 3D linear quad: all four lanes hit one texel, so each plane's four corners
/// load once and each channel blends across the four lane fractions.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_linear_uniform_impl<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    xa0: usize,
    xa1: usize,
    ya0: usize,
    ya1: usize,
    za0: usize,
    za1: usize,
    fx: Lane4,
    fy: Lane4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let index = |z: usize, y: usize, x: usize| {
        if POT {
            (z << plane_shift) | (y << w_shift) | x
        } else {
            z * plane_stride + y * w + x
        }
    };
    let fetch = |raw: usize| fetch_3d_u8::<POT>(pixels, raw, bound, scale);
    let c00 = fetch(index(za0, ya0, xa0));
    let c10 = fetch(index(za0, ya0, xa1));
    let c01 = fetch(index(za0, ya1, xa0));
    let c11 = fetch(index(za0, ya1, xa1));
    let lo0 = blend_plane_channel::<0>(c00, c10, c01, c11, fx, fy);
    let lo1 = blend_plane_channel::<1>(c00, c10, c01, c11, fx, fy);
    let lo2 = blend_plane_channel::<2>(c00, c10, c01, c11, fx, fy);
    let lo3 = blend_plane_channel::<3>(c00, c10, c01, c11, fx, fy);
    let d00 = fetch(index(za1, ya0, xa0));
    let d10 = fetch(index(za1, ya0, xa1));
    let d01 = fetch(index(za1, ya1, xa0));
    let d11 = fetch(index(za1, ya1, xa1));
    let q = q & 3;
    out[0].0[q] = lerp_lane4_splat(
        lo0,
        blend_plane_channel::<0>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[1].0[q] = lerp_lane4_splat(
        lo1,
        blend_plane_channel::<1>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[2].0[q] = lerp_lane4_splat(
        lo2,
        blend_plane_channel::<2>(d00, d10, d01, d11, fx, fy),
        fz,
    );
    out[3].0[q] = lerp_lane4_splat(
        lo3,
        blend_plane_channel::<3>(d00, d10, d01, d11, fx, fy),
        fz,
    );
}

/// Runtime POT dispatch around the shared-corner 3D blend; two callers keep it outlined.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_linear_uniform_into(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    pot: bool,
    xa0: usize,
    xa1: usize,
    ya0: usize,
    ya1: usize,
    za0: usize,
    za1: usize,
    fx: Lane4,
    fy: Lane4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pot {
        sample_3d_linear_uniform_impl::<true>(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
    } else {
        sample_3d_linear_uniform_impl::<false>(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
    }
}

/// Writes one linear 3D quad from resolved tap vectors, with explicit lanes. Inlined so the
/// nine tap vectors never cross a wasm ABI boundary, and unpacked to scalars before the lane
/// loop so the four lanes keep no vector state live across their gathers.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_linear_blend_into<const POT: bool>(
    pixels: &[[u8; 4]],
    w: usize,
    plane_stride: usize,
    w_shift: u32,
    plane_shift: u32,
    x0: Tap4,
    x1: Tap4,
    fx: Lane4,
    y0: Tap4,
    y1: Tap4,
    fy: Lane4,
    z0: Tap4,
    z1: Tap4,
    fz: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if pixels.is_empty() {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if x_taps_uniform(x0, x1) && x_taps_uniform(y0, y1) && x_taps_uniform(z0, z1) {
        let (xa0, xa1) = (tap_lane::<0>(x0), tap_lane::<0>(x1));
        let (ya0, ya1) = (tap_lane::<0>(y0), tap_lane::<0>(y1));
        let (za0, za1) = (tap_lane::<0>(z0), tap_lane::<0>(z1));
        sample_3d_linear_uniform_into(
            pixels,
            w,
            plane_stride,
            w_shift,
            plane_shift,
            POT,
            xa0,
            xa1,
            ya0,
            ya1,
            za0,
            za1,
            fx,
            fy,
            fz,
            out,
            q,
        );
        return;
    }
    let bound = pixels.len() - 1;
    let scale = Lane4::splat_f32(INV_255);
    let (x0, x1, fx) = (tap_array(x0), tap_array(x1), fx.to_f32s());
    let (y0, y1, fy) = (tap_array(y0), tap_array(y1), fy.to_f32s());
    let (z0, z1, fz) = (tap_array(z0), tap_array(z1), fz.to_f32s());
    let mut px = [Lane4::zero(); 4];
    for l in 0..4 {
        let (r00, r10, r01, r11) = if POT {
            let z0b = z0[l] << plane_shift;
            let z1b = z1[l] << plane_shift;
            let y0b = y0[l] << w_shift;
            let y1b = y1[l] << w_shift;
            (z0b | y0b, z0b | y1b, z1b | y0b, z1b | y1b)
        } else {
            let z0b = z0[l] * plane_stride;
            let z1b = z1[l] * plane_stride;
            let y0b = y0[l] * w;
            let y1b = y1[l] * w;
            (z0b + y0b, z0b + y1b, z1b + y0b, z1b + y1b)
        };
        let fx = Lane4::splat_f32(fx[l]);
        let fy = Lane4::splat_f32(fy[l]);
        let lo = blend_rgba_splat(
            fetch_3d_u8::<POT>(pixels, r00 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r00 + x1[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r10 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r10 + x1[l], bound, scale),
            fx,
            fy,
        );
        let hi = blend_rgba_splat(
            fetch_3d_u8::<POT>(pixels, r01 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r01 + x1[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r11 + x0[l], bound, scale),
            fetch_3d_u8::<POT>(pixels, r11 + x1[l], bound, scale),
            fx,
            fy,
        );
        px[l] = lerp_lane4_splat(lo, hi, Lane4::splat_f32(fz[l]));
    }
    write_quad_into(out, q, Lane4::transpose4(px));
}

/// Linear plain-POT 3D quad kernel, with both wrap kinds resolved by the caller.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_quad_linear_plain_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    w_shift: u32,
    plane_shift: u32,
    x_repeat: bool,
    x_bound: i32,
    y_repeat: bool,
    y_bound: i32,
    z_repeat: bool,
    z_bound: i32,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let (Some(x), Some(y), Some(zt)) = (
        fast_taps_plain_bound(u, x_bound, x_repeat),
        fast_taps_plain_bound(v, y_bound, y_repeat),
        fast_taps_plain_bound(z, z_bound, z_repeat),
    ) else {
        return false;
    };
    let plane_stride = w.saturating_mul(h);
    sample_3d_linear_blend_into::<true>(
        pixels,
        w,
        plane_stride,
        w_shift,
        plane_shift,
        x.0,
        x.1,
        x.2,
        y.0,
        y.1,
        y.2,
        zt.0,
        zt.1,
        zt.2,
        out,
        q,
    );
    true
}

/// Samples one RGBA8 3D quad at a single level, writing `out[q]`; false for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    pot: bool,
    w_shift: u32,
    plane_shift: u32,
    rs: TapRule,
    rt: TapRule,
    rr: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    if filter == FilterMode::Linear && pot {
        if let (Some((xr, xb)), Some((yr, yb)), Some((zr, zb))) =
            (plain_tap_rule(rs), plain_tap_rule(rt), plain_tap_rule(rr))
        {
            return sample_3d_quad_linear_plain_into(
                pixels,
                w,
                h,
                w_shift,
                plane_shift,
                xr,
                xb,
                yr,
                yb,
                zr,
                zb,
                u,
                v,
                z,
                out,
                q,
            );
        }
    }
    sample_3d_quad_generic_into(
        pixels,
        w,
        h,
        pot,
        w_shift,
        plane_shift,
        rs,
        rt,
        rr,
        filter,
        u,
        v,
        z,
        out,
        q,
    )
}

/// General 3D quad kernel for nearest, NPOT and mirrored wraps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_3d_quad_generic_into(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    pot: bool,
    w_shift: u32,
    plane_shift: u32,
    rs: TapRule,
    rt: TapRule,
    rr: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    z: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let plane_stride = w.saturating_mul(h);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys), Some(zs)) = (
                nearest_rule_4(rs, u),
                nearest_rule_4(rt, v),
                nearest_rule_4(rr, z),
            ) else {
                return false;
            };
            if pot {
                sample_3d_nearest_blend_into::<true>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    xs,
                    ys,
                    zs,
                    out,
                    q,
                );
            } else {
                sample_3d_nearest_blend_into::<false>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    xs,
                    ys,
                    zs,
                    out,
                    q,
                );
            }
        }
        FilterMode::Linear => {
            let Some(x) = fast_taps_rule(rs, u) else {
                return false;
            };
            let Some(y) = fast_taps_rule(rt, v) else {
                return false;
            };
            let Some(zt) = fast_taps_rule(rr, z) else {
                return false;
            };
            if pot {
                sample_3d_linear_blend_into::<true>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    x.0,
                    x.1,
                    x.2,
                    y.0,
                    y.1,
                    y.2,
                    zt.0,
                    zt.1,
                    zt.2,
                    out,
                    q,
                );
            } else {
                sample_3d_linear_blend_into::<false>(
                    pixels,
                    w,
                    plane_stride,
                    w_shift,
                    plane_shift,
                    x.0,
                    x.1,
                    x.2,
                    y.0,
                    y.1,
                    y.2,
                    zt.0,
                    zt.1,
                    zt.2,
                    out,
                    q,
                );
            }
        }
    }
    true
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
    let (lw, lh, ld) = (level.width, level.height, level.depth.max(1));
    if lw == 0 || lh == 0 || ld == 0 || level.is_srgb() || level.format.is_u8_integer() {
        return false;
    }
    let TexelData::U8(bytes) = &level.data else {
        return false;
    };
    let Some(texels) = (lw as usize)
        .checked_mul(lh as usize)
        .and_then(|p| p.checked_mul(ld as usize))
    else {
        return false;
    };
    let Some(len) = texels.checked_mul(4) else {
        return false;
    };
    let Some(bytes) = bytes.get(..len) else {
        return false;
    };
    let pixels = bytes.as_chunks::<4>().0;
    if pixels.len() != texels {
        return false;
    }
    let rs = TapRule::from_axis(axis_wrap(lw, state.wrap_s));
    let rt = TapRule::from_axis(axis_wrap(lh, state.wrap_t));
    let rr = TapRule::from_axis(axis_wrap(ld, state.wrap_r));
    let pot = lw.is_power_of_two() && lh.is_power_of_two() && ld.is_power_of_two();
    let w_shift = lw.trailing_zeros();
    let plane_shift = lh.trailing_zeros() + w_shift;
    let (wu, hu) = (lw as usize, lh as usize);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_3d_quad_into(
            pixels,
            wu,
            hu,
            pot,
            w_shift,
            plane_shift,
            rs,
            rt,
            rr,
            filter,
            u.0[q],
            v.0[q],
            w.0[q],
            out,
            q,
        ) {
            return false;
        }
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
