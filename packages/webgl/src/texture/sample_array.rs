// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// One lane of `sample_cube_lod`, outlined so the four-lane loop keeps no results in XMMs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_lod_lane(
    tex: &Texture,
    state: &SamplerState,
    faces: &[usize; 4],
    ss: &[f32; 4],
    ts: &[f32; 4],
    ls: &[f32; 4],
    out: &mut [[f32; 4]; 4],
    lane: usize,
) {
    let lane = lane & 3;
    let c = tex.sample_face_lod(faces[lane], ss[lane], ts[lane], ls[lane], state);
    out[0][lane] = c[0];
    out[1][lane] = c[1];
    out[2][lane] = c[2];
    out[3][lane] = c[3];
}

/// Samples one image of a level at `(s, t)`, using the level's image stride.
pub(super) fn sample_layer_level(
    level: &MipLevel,
    layer: usize,
    s_bits: u32,
    t_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || layer >= level.depth.max(1) as usize {
        return [0.0; 4];
    }
    let base = layer * level.image_texels();
    if level.is_srgb() {
        return sample_layer_level_srgb(level, base, w, h, s_bits, t_bits, filter, wrap_s, wrap_t);
    }
    let fetch = |x: usize, y: usize| read_level_bits(level, base + y * w as usize + x);
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(xi, yi);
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
            let (a0, a1, a2, a3) = fetch(x0, y0);
            let (b0, b1, b2, b3) = fetch(x1, y0);
            let (c0, c1, c2, c3) = fetch(x0, y1);
            let (d0, d1, d2, d3) = fetch(x1, y1);
            blend_layer_bits(
                a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
            )
        }
    }
}

/// sRGB-decoding sibling of [`sample_layer_level`], outlined to keep its LUT out of the
/// linear path's frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_layer_level_srgb(
    level: &MipLevel,
    base: usize,
    w: u32,
    h: u32,
    s_bits: u32,
    t_bits: u32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    let fetch = |x: usize, y: usize| read_level_srgb_bits(level, base + y * w as usize + x);
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_nearest_bits(s_bits, w, wrap_s);
            let yi = wrap_nearest_bits(t_bits, h, wrap_t);
            let (a0, a1, a2, a3) = fetch(xi, yi);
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
            let (a0, a1, a2, a3) = fetch(x0, y0);
            let (b0, b1, b2, b3) = fetch(x1, y0);
            let (c0, c1, c2, c3) = fetch(x0, y1);
            let (d0, d1, d2, d3) = fetch(x1, y1);
            blend_layer_bits(
                a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
            )
        }
    }
}

/// Exact layer texel fetch; out-of-range reads `[0, 0, 0, 0]` per ES 3.0 §8.9.2.
pub(super) fn fetch_layer_texel(level: &MipLevel, layer: usize, x: i64, y: i64) -> [f32; 4] {
    let (w, h) = (level.width as i64, level.height as i64);
    if x < 0 || y < 0 || x >= w || y >= h || layer >= level.depth.max(1) as usize {
        return [0.0; 4];
    }
    let c = read_level_texel(
        level,
        layer * level.image_texels() + y as usize * w as usize + x as usize,
    );
    if level.is_srgb() {
        srgb_rgba(c)
    } else {
        c
    }
}

/// Clamps a float layer index to a valid array layer.
pub(super) fn array_layer(layer_f: f32, depth: u32) -> usize {
    if !layer_f.is_finite() {
        return 0;
    }
    let last = depth.max(1) as i64 - 1;
    (round_nonneg(layer_f) as i64).min(last) as usize
}

/// The one array layer every active lane resolves to, or `None` when they disagree.
#[inline(always)]
pub(super) fn uniform_array_layer(layer: &Lane16, qm: u8, depth: u32) -> Option<usize> {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if qm == 0xF {
            let last = depth.max(1) as i64 - 1;
            let last_i = last as i32;
            let last_f = Lane4::splat_f32(last as f32);
            let zero = Lane4::zero();
            let half = Lane4::splat_f32(0.5);
            let one = i32x4_splat(1);
            let abs_mask = i32x4_splat(0x7fff_ffff);
            let inf_bits = i32x4_splat(0x7f80_0000);
            let layer_lane = |x: Lane4| -> v128 {
                let t = x.trunc();
                let frac = x.sub(t);
                let inc = v128_and(frac.ge(half).0, one);
                let tc = t.max(zero).min(last_f);
                let ti = crate::math::trunc_i32_bounded_v128(tc.0);
                let r = i32x4_min(i32x4_add(ti, inc), i32x4_splat(last_i));
                let finite = i32x4_lt(v128_and(x.0, abs_mask), inf_bits);
                lane_select_i32(r, i32x4_splat(0), finite)
            };
            let r0 = layer_lane(layer.0[0]);
            let r1 = layer_lane(layer.0[1]);
            let r2 = layer_lane(layer.0[2]);
            let r3 = layer_lane(layer.0[3]);
            let lo = i32x4_min(i32x4_min(r0, r1), i32x4_min(r2, r3));
            let hi = i32x4_max(i32x4_max(r0, r1), i32x4_max(r2, r3));
            let same = i32x4_shuffle::<0, 0, 0, 0>(lo, lo);
            let eq = v128_and(i32x4_eq(lo, hi), i32x4_eq(lo, same));
            if i8x16_bitmask(eq) == 0xffff {
                return Some(i32x4_extract_lane::<0>(lo) as usize);
            }
            return None;
        }
    }
    let mut found: Option<usize> = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        for l in layer.0[q].to_f32s() {
            let idx = array_layer(l, depth);
            match found {
                Some(prev) if prev != idx => return None,
                _ => found = Some(idx),
            }
        }
    }
    found
}

/// One RGBA8 array layer's pixels, sliced out of a level's storage.
#[inline(always)]
pub(super) fn array_layer_pixels(level: &MipLevel, layer: usize) -> Option<&[[u8; 4]]> {
    let TexelData::U8(bytes) = &level.data else {
        return None;
    };
    let image = level.image_texels();
    if image == 0 {
        return None;
    }
    let start = layer.checked_mul(image)?.checked_mul(4)?;
    let slice = bytes.get(start..start.checked_add(image * 4)?)?;
    Some(slice.as_chunks::<4>().0)
}

/// Samples one RGBA8 pixel slice (a whole level or one array layer) with the widest kernel.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_slice_4quads(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let (ws, wt) = (axis_wrap(w, state.wrap_s), axis_wrap(h, state.wrap_t));
    let pot = w.is_power_of_two() && h.is_power_of_two();
    match (FastWrap::new(ws), FastWrap::new(wt)) {
        (Some(fs), Some(ft)) if pot => match filter {
            FilterMode::Linear => sample_u8_linear_pot_4quads(pixels, w, h, fs, ft, u, v, qm, out),
            FilterMode::Nearest => {
                sample_u8_nearest_pot_4quads(pixels, w, h, fs, ft, u, v, qm, out)
            }
        },
        _ => match filter {
            FilterMode::Linear => sample_u8_linear_npot_4quads(pixels, w, h, ws, wt, u, v, qm, out),
            FilterMode::Nearest => {
                sample_u8_nearest_npot_4quads(pixels, w, h, ws, wt, u, v, qm, out)
            }
        },
    }
}

/// Writes one float into lane `lane` of a vector, for the scalar-lane sample helpers.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn replace_f32_lane(v: v128, lane: usize, x: f32) -> v128 {
    match lane {
        0 => f32x4_replace_lane::<0>(v, x),
        1 => f32x4_replace_lane::<1>(v, x),
        2 => f32x4_replace_lane::<2>(v, x),
        _ => f32x4_replace_lane::<3>(v, x),
    }
}

/// Writes one sampled lane's four channels straight into quad `q` of `out`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_lane_into(out: &mut [Lane16; 4], q: usize, lane: usize, c: [f32; 4]) {
    let q = q & 3;
    let lane = lane & 3;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        out[0].0[q] = Lane4(replace_f32_lane(out[0].0[q].0, lane, c[0]));
        out[1].0[q] = Lane4(replace_f32_lane(out[1].0[q].0, lane, c[1]));
        out[2].0[q] = Lane4(replace_f32_lane(out[2].0[q].0, lane, c[2]));
        out[3].0[q] = Lane4(replace_f32_lane(out[3].0[q].0, lane, c[3]));
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out[0].0[q].0[lane] = c[0].to_bits();
        out[1].0[q].0[lane] = c[1].to_bits();
        out[2].0[q].0[lane] = c[2].to_bits();
        out[3].0[q].0[lane] = c[3].to_bits();
    }
}

/// Samples one 2D-array lane straight into quad `q` of `out`, so the batch keeps no
/// lane vectors live across the four scalar samples.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_array_lane_into(
    tex: &Texture,
    state: &SamplerState,
    us: &[f32; 4],
    vs: &[f32; 4],
    ls: &[f32; 4],
    lods: Option<&[f32; 4]>,
    out: &mut [Lane16; 4],
    q: usize,
    lane: usize,
) {
    let lane = lane & 3;
    let lod = lods.map_or(0.0, |v| v[lane]);
    let c = sample_array_lane(tex, state, us[lane], vs[lane], ls[lane], lod);
    write_lane_into(out, q, lane, c);
}

/// Samples one 2D-array lane at `layer_f` and explicit `lod`.
#[inline(never)]
pub(super) fn sample_array_lane(
    tex: &Texture,
    state: &SamplerState,
    u: f32,
    v: f32,
    layer_f: f32,
    lod: f32,
) -> [f32; 4] {
    let Some((window, _)) = tex.level_window(0, state) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let Some(base) = window.first() else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let layer = array_layer(layer_f, base.depth);
    let last = window.len().saturating_sub(1);
    let l = if lod.is_finite() {
        state.clamp_lod(lod).max(0.0)
    } else {
        0.0
    };
    if l <= 0.0 {
        return sample_layer_level(
            base,
            layer,
            u.to_bits(),
            v.to_bits(),
            state.mag_filter,
            state.wrap_s,
            state.wrap_t,
        );
    }
    let l = l.min(last as f32);
    match state.mip_filter {
        MipFilterMode::None => sample_layer_level(
            base,
            layer,
            u.to_bits(),
            v.to_bits(),
            state.min_filter,
            state.wrap_s,
            state.wrap_t,
        ),
        MipFilterMode::Nearest => {
            let idx = nearest_level(l, last);
            let Some(level) = window.get(idx) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            sample_layer_level(
                level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            )
        }
        MipFilterMode::Linear => {
            let lo = (l.floor() as usize).min(last);
            let hi = (lo + 1).min(last);
            let Some(lo_level) = window.get(lo) else {
                return [0.0, 0.0, 0.0, 1.0];
            };
            let a = sample_layer_level(
                lo_level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            );
            let Some(hi_level) = window.get(hi) else {
                return a;
            };
            let b = sample_layer_level(
                hi_level,
                layer,
                u.to_bits(),
                v.to_bits(),
                state.min_filter,
                state.wrap_s,
                state.wrap_t,
            );
            lerp4(a, b, l - lo as f32)
        }
    }
}

/// Samples one RGBA8 array quad at a single level, writing `out[q]`; false for huge coords.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_array_quad_into(
    pixels: &[[u8; 4]],
    w: usize,
    base_layers: u32,
    layers: u32,
    layer_stride: usize,
    ws: TapRule,
    wt: TapRule,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    layer: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let scale = Lane4::splat_f32(INV_255);
    let ls = layer.to_f32s();
    let layer_idx = [
        array_layer(ls[0], base_layers),
        array_layer(ls[1], base_layers),
        array_layer(ls[2], base_layers),
        array_layer(ls[3], base_layers),
    ];
    let fetch =
        |index: usize| Lane4::from_u8x4(pixels.get(index).copied().unwrap_or([0; 4])).mul(scale);
    match filter {
        FilterMode::Nearest => {
            let (Some(xs), Some(ys)) = (nearest_rule_4(ws, u), nearest_rule_4(wt, v)) else {
                return false;
            };
            let (xs, ys) = (tap_array(xs), tap_array(ys));
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                if layer_idx[l] < layers as usize {
                    px[l] = fetch(layer_idx[l] * layer_stride + ys[l] * w + xs[l]);
                }
            }
            write_quad_into(out, q, Lane4::transpose4(px));
        }
        FilterMode::Linear => {
            let Some(x) = fast_taps_rule(ws, u) else {
                return false;
            };
            let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2.to_f32s());
            let Some(y) = fast_taps_rule(wt, v) else {
                return false;
            };
            let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2.to_f32s());
            let mut px = [Lane4::zero(); 4];
            for l in 0..4 {
                if layer_idx[l] >= layers as usize {
                    continue;
                }
                let base = layer_idx[l] * layer_stride;
                let r0 = base + y0[l] * w;
                let r1 = base + y1[l] * w;
                px[l] = blend_rgba(
                    fetch(r0 + x0[l]),
                    fetch(r0 + x1[l]),
                    fetch(r1 + x0[l]),
                    fetch(r1 + x1[l]),
                    fx[l],
                    fy[l],
                );
            }
            write_quad_into(out, q, Lane4::transpose4(px));
        }
    }
    true
}

/// Batched 2D-array RGBA8 path: resolves the level window and storage once per batch.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_array_16_fast(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    layer: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let Some((idx, filter)) = batch_lod_plan(state, max, lod, qm) else {
        return false;
    };
    let Some(level) = levels.get(idx) else {
        return false;
    };
    let Some(base) = levels.first() else {
        return false;
    };
    let (w, h, layers) = (level.width, level.height, level.depth.max(1));
    if w == 0 || h == 0 || layers == 0 || level.is_srgb() {
        return false;
    }
    let TexelData::U8(bytes) = &level.data else {
        return false;
    };
    let Some(texels) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|p| p.checked_mul(layers as usize))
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
    let ws = TapRule::from_axis(axis_wrap(w, state.wrap_s));
    let wt = TapRule::from_axis(axis_wrap(h, state.wrap_t));
    let wu = w as usize;
    let layer_stride = wu.saturating_mul(h as usize);
    let base_layers = base.depth.max(1);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        if !sample_array_quad_into(
            pixels,
            wu,
            base_layers,
            layers,
            layer_stride,
            ws,
            wt,
            filter,
            u.0[q],
            v.0[q],
            layer.0[q],
            out,
            q,
        ) {
            return false;
        }
    }
    true
}
