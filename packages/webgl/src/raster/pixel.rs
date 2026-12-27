// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::texture::{f16_to_f32, f32x4_to_f16x4};

/// Applies the stencil and depth tests, including the fail/zfail operations.
pub(super) fn test_pixel(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
) -> bool {
    if state.stencil.enabled {
        if let Some(buf) = target.stencil.as_mut() {
            let face = stencil_face(state, front);
            let cur = buf[idx];
            if !stencil_test(face, cur) {
                buf[idx] = stencil_write(cur, face.fail.apply(cur, face.ref_val), face.write_mask);
                return false;
            }
        }
    }
    if state.depth.test_enabled {
        if let Some(buf) = target.depth.as_ref() {
            if !state.depth.func.test_f32(depth, buf[idx]) {
                if state.stencil.enabled {
                    if let Some(st) = target.stencil.as_mut() {
                        let face = stencil_face(state, front);
                        let cur = st[idx];
                        st[idx] = stencil_write(
                            cur,
                            face.zfail.apply(cur, face.ref_val),
                            face.write_mask,
                        );
                    }
                }
                return false;
            }
        }
    }
    true
}

/// Writes the stencil zpass and depth planes for a fragment that already passed the tests.
#[inline(always)]
pub(super) fn write_pixel_planes(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
) {
    target.samples_passed = true;
    if state.stencil.enabled {
        if let Some(buf) = target.stencil.as_mut() {
            let face = stencil_face(state, front);
            let cur = buf[idx];
            buf[idx] = stencil_write(cur, face.zpass.apply(cur, face.ref_val), face.write_mask);
        }
    }
    if state.depth.test_enabled && state.depth.write_mask {
        if let Some(buf) = crate::target::depth_plane_mut(&mut target.depth) {
            buf[idx] = depth;
        }
    }
}

/// Slow color-output write: blending, masked writes, sRGB encode, or float planes.
/// Channel values arrive as bits so no XMM argument stays live across the plane calls.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_color_slow(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r_bits: u32,
    g_bits: u32,
    b_bits: u32,
    a_bits: u32,
) {
    let force = state.force_opaque_alpha;
    let mask = force_alpha_mask(state.color_mask, force);
    let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
        return;
    };
    let Some(Some(plane)) = target.colors.get_mut(att) else {
        return;
    };
    let color = || {
        [
            f32::from_bits(r_bits),
            f32::from_bits(g_bits),
            f32::from_bits(b_bits),
            f32::from_bits(a_bits),
        ]
    };
    let (out, packed) = if state.blend.enabled {
        let dst = plane.read_rgba(idx);
        (
            force_alpha(blend_rgba(color(), dst, &state.blend), force),
            None,
        )
    } else if state.color_mask == [true; 4] {
        let c = color();
        (
            force_alpha(c, force),
            Some(force_alpha_packed(pack_u8x4(c), force)),
        )
    } else {
        (force_alpha(color(), force), None)
    };
    if let Some(packed) = packed {
        // Pre-packed linear bytes only apply to a linear plane; sRGB must encode.
        if let ColorPlane::Rgba8(px) = &mut *plane {
            if !px.srgb {
                let base = idx * 4;
                if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                    for (d, s) in dst.iter_mut().zip(packed) {
                        *d = s;
                    }
                }
                return;
            }
        }
    }
    plane.write_rgba(idx, out, mask);
}

/// Fast linear-RGBA8 `Add` blend variants whose formulas mirror `blend_rgba`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LinearBlendKind {
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`.
    SrcAlpha,
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ONE`/`ONE_MINUS_SRC_ALPHA`.
    AlphaOne,
    /// RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ZERO`/`ONE`.
    KeepAlpha,
    /// RGB and alpha `ONE`/`ONE_MINUS_SRC_ALPHA`.
    Premult,
    /// RGB and alpha `ONE`/`ONE`.
    OneOne,
    /// RGB and alpha `SRC_ALPHA`/`ONE`.
    SrcAlphaOne,
}

/// True for the additive `ONE`/`ONE` `Add` blend family on every channel.
#[inline(always)]
pub(super) fn is_one_one_add_blend(blend: &BlendState) -> bool {
    blend.enabled
        && blend.eq_rgb == BlendEquation::Add
        && blend.eq_alpha == BlendEquation::Add
        && blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::One
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::One
}

/// Recognizes the linear-RGBA8 `Add` blend families that `blend_linear_px` mirrors.
#[inline(always)]
pub(super) fn linear_blend_kind(blend: &BlendState) -> Option<LinearBlendKind> {
    if blend.eq_rgb != BlendEquation::Add || blend.eq_alpha != BlendEquation::Add {
        return None;
    }
    match (
        blend.src_rgb,
        blend.dst_rgb,
        blend.src_alpha,
        blend.dst_alpha,
    ) {
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::SrcAlpha),
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::AlphaOne),
        (
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::Zero,
            BlendFactor::One,
        ) => Some(LinearBlendKind::KeepAlpha),
        (
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::One,
            BlendFactor::OneMinusSrcAlpha,
        ) => Some(LinearBlendKind::Premult),
        (BlendFactor::One, BlendFactor::One, BlendFactor::One, BlendFactor::One) => {
            Some(LinearBlendKind::OneOne)
        }
        (BlendFactor::SrcAlpha, BlendFactor::One, BlendFactor::SrcAlpha, BlendFactor::One) => {
            Some(LinearBlendKind::SrcAlphaOne)
        }
        _ => None,
    }
}

/// Correctly rounded `x / 255` for the `0..=255` destination bytes, with no divider: `1/255`
/// is not representable, so the reciprocal multiply is corrected by its exact residual. Two
/// plain operations match `div_255` for every byte value without needing a scalar FMA.
#[inline(always)]
pub(super) fn div_255_scalar(x: f32) -> f32 {
    let recip = 1.0 / 255.0;
    let approx = x * recip;
    let residual = x - approx * 255.0;
    approx + residual * recip
}

/// Direct linear-RGBA8 `Add` blend for one pixel, matching `blend_rgba` then
/// `ColorPlane::write_rgba` bit for bit for every `LinearBlendKind`.
#[inline(always)]
pub(super) fn blend_linear_px(dst: [u8; 4], src: [f32; 4], kind: LinearBlendKind) -> [u8; 4] {
    let d = [
        div_255_scalar(dst[0] as f32),
        div_255_scalar(dst[1] as f32),
        div_255_scalar(dst[2] as f32),
        div_255_scalar(dst[3] as f32),
    ];
    let (sr, sg, sb, sa) = (src[0], src[1], src[2], src[3]);
    let inv = 1.0 - sa;
    let out = match kind {
        LinearBlendKind::SrcAlpha => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * sa + d[3] * inv,
        ],
        LinearBlendKind::AlphaOne => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * 1.0 + d[3] * inv,
        ],
        LinearBlendKind::KeepAlpha => [
            sr * sa + d[0] * inv,
            sg * sa + d[1] * inv,
            sb * sa + d[2] * inv,
            sa * 0.0 + d[3] * 1.0,
        ],
        LinearBlendKind::Premult => [
            sr + d[0] * inv,
            sg + d[1] * inv,
            sb + d[2] * inv,
            sa + d[3] * inv,
        ],
        LinearBlendKind::OneOne => [sr + d[0], sg + d[1], sb + d[2], sa + d[3]],
        LinearBlendKind::SrcAlphaOne => [
            sr * sa + d[0],
            sg * sa + d[1],
            sb * sa + d[2],
            sa * sa + d[3],
        ],
    };
    out.map(pack_u8)
}

/// One destination channel of a packed RGBA8 quad as `0.0..=255.0` float lanes.
/// Only the wasm quad test helper below calls this variant.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cfg_attr(not(test), allow(dead_code))]
#[inline(always)]
pub(super) fn dst_channel(words: [u32; 4], shift: u32) -> Lane4 {
    let v = i32x4(
        words[0] as i32,
        words[1] as i32,
        words[2] as i32,
        words[3] as i32,
    );
    let c = v128_and(i32x4_shr(v, shift), i32x4_splat(0xFF));
    Lane4(f32x4_convert_u32x4(c))
}

/// One destination channel of a packed RGBA8 quad as `0.0..=255.0` float lanes.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn dst_channel(words: [u32; 4], shift: u32) -> Lane4 {
    Lane4::from_f32s(
        ((words[0] >> shift) & 0xFF) as f32,
        ((words[1] >> shift) & 0xFF) as f32,
        ((words[2] >> shift) & 0xFF) as f32,
        ((words[3] >> shift) & 0xFF) as f32,
    )
}

/// One RGB channel of `blend_linear_px`, specialized on the blend family at compile time.
#[inline(always)]
pub(super) fn blend_target_channel<const KIND: u8>(
    src: Lane4,
    sa: Lane4,
    d: Lane4,
    inv: Lane4,
) -> Lane4 {
    if KIND == 1 || KIND == 2 || KIND == 3 {
        src.mul(sa).add(d.mul(inv))
    } else if KIND == 4 {
        src.add(d.mul(inv))
    } else if KIND == 5 {
        src.add(d)
    } else {
        src.mul(sa).add(d)
    }
}

/// The alpha channel of `blend_linear_px`, specialized on the blend family at compile time.
#[inline(always)]
pub(super) fn blend_target_alpha<const KIND: u8>(sa: Lane4, d: Lane4, inv: Lane4) -> Lane4 {
    if KIND == 1 {
        sa.mul(sa).add(d.mul(inv))
    } else if KIND == 2 {
        sa.mul(Lane4::splat_f32(1.0)).add(d.mul(inv))
    } else if KIND == 3 {
        sa.mul(Lane4::zero()).add(d.mul(Lane4::splat_f32(1.0)))
    } else if KIND == 4 {
        sa.add(d.mul(inv))
    } else if KIND == 5 {
        sa.add(d)
    } else {
        sa.mul(sa).add(d)
    }
}

/// One four-pixel quad of the untiled linear-RGBA8 flush as packed words, matching
/// `blend_linear_px` bit for bit. `KIND` is `0` opaque, else the blend order plus one.
/// The wasm path blends quads through `dispatch::blend_target_quad_words_kind`; this
/// variant only serves the unit test.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cfg_attr(not(test), allow(dead_code))]
#[inline(always)]
pub(super) fn blend_target_quad_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [u32; 4],
    alpha_or: u32,
) -> [u32; 4] {
    if KIND == 0 {
        return pack_rgba8_quad_or_words(sr, sg, sb, sa, alpha_or);
    }
    let inv = Lane4::splat_f32(1.0).sub(sa);
    let r = blend_target_channel::<KIND>(sr, sa, div_255(dst_channel(dst, 0)), inv);
    let mut packed = pack_u8_lanes(r);
    let g = blend_target_channel::<KIND>(sg, sa, div_255(dst_channel(dst, 8)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(g), 8));
    let b = blend_target_channel::<KIND>(sb, sa, div_255(dst_channel(dst, 16)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(b), 16));
    let a = blend_target_alpha::<KIND>(sa, div_255(dst_channel(dst, 24)), inv);
    packed = v128_or(packed, i32x4_shl(pack_u8_lanes(a), 24));
    let packed = v128_or(packed, i32x4_splat(alpha_or as i32));
    [
        i32x4_extract_lane::<0>(packed) as u32,
        i32x4_extract_lane::<1>(packed) as u32,
        i32x4_extract_lane::<2>(packed) as u32,
        i32x4_extract_lane::<3>(packed) as u32,
    ]
}

/// One four-pixel quad of the untiled linear-RGBA8 flush as packed words, matching
/// `blend_linear_px` bit for bit. `KIND` is `0` opaque, else the blend order plus one.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn blend_target_quad_kind<const KIND: u8>(
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [u32; 4],
    alpha_or: u32,
) -> [u32; 4] {
    if KIND == 0 {
        return pack_rgba8_quad_or_words(sr, sg, sb, sa, alpha_or);
    }
    let inv = Lane4::splat_f32(1.0).sub(sa);
    let r = blend_target_channel::<KIND>(sr, sa, div_255(dst_channel(dst, 0)), inv);
    let g = blend_target_channel::<KIND>(sg, sa, div_255(dst_channel(dst, 8)), inv);
    let b = blend_target_channel::<KIND>(sb, sa, div_255(dst_channel(dst, 16)), inv);
    let a = blend_target_alpha::<KIND>(sa, div_255(dst_channel(dst, 24)), inv);
    pack_rgba8_quad_or_words(r, g, b, a, alpha_or)
}

/// Writes one color output `i` of a fragment that already passed the tests.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_color(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    if !state.blend.enabled && state.color_mask == [true; 4] {
        let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
            return;
        };
        let Some(Some(plane)) = target.colors.get_mut(att) else {
            return;
        };
        match &mut *plane {
            ColorPlane::Rgba8(px) if !px.srgb => {
                let packed = force_alpha_packed(pack_u8x4([r, g, b, a]), state.force_opaque_alpha);
                let base = idx * 4;
                if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                    for (d, s) in dst.iter_mut().zip(packed) {
                        *d = s;
                    }
                }
                return;
            }
            ColorPlane::Rgba32F(_) => {
                let out = force_alpha([r, g, b, a], state.force_opaque_alpha);
                let base = idx * 4;
                if let Some(floats) = plane.try_as_f32_mut() {
                    if let Some(dst) = floats.get_mut(base..base + 4) {
                        for (slot, value) in dst.iter_mut().zip(out) {
                            *slot = value;
                        }
                    }
                    return;
                }
            }
            ColorPlane::Rgba16F(_) => {
                let out = force_alpha([r, g, b, a], state.force_opaque_alpha);
                let base = idx * 4;
                if let Some(halves) = plane.as_f16_mut() {
                    if let Some(dst) = halves.get_mut(base..base + 4) {
                        let lane = Lane4::from_f32s(out[0], out[1], out[2], out[3]);
                        dst.copy_from_slice(&f32x4_to_f16x4(lane));
                    }
                    return;
                }
            }
            _ => {}
        }
    } else if state.blend.enabled && state.color_mask == [true; 4] {
        if let Some(kind) = linear_blend_kind(&state.blend) {
            let Some(att) = state.draw_buffers.get(i).copied().flatten() else {
                return;
            };
            let Some(Some(plane)) = target.colors.get_mut(att) else {
                return;
            };
            if let ColorPlane::Rgba8(px) = &mut *plane {
                if !px.srgb {
                    let base = idx * 4;
                    if let Some(dst) = px.bytes.get_mut(base..base + 4) {
                        let mut cur = [0u8; 4];
                        cur.copy_from_slice(dst);
                        let out = blend_linear_px(cur, [r, g, b, a], kind);
                        let out = force_alpha_packed(out, state.force_opaque_alpha);
                        dst.copy_from_slice(&out);
                    }
                    return;
                }
            }
            if let Some(halves) = plane.as_f16_mut() {
                let base = idx * 4;
                if let Some(dst) = halves.get_mut(base..base + 4) {
                    let cur = [
                        f16_to_f32(dst[0]),
                        f16_to_f32(dst[1]),
                        f16_to_f32(dst[2]),
                        f16_to_f32(dst[3]),
                    ];
                    let blended = blend_rgba([r, g, b, a], cur, &state.blend);
                    let out = force_alpha(blended, state.force_opaque_alpha);
                    let lane = Lane4::from_f32s(out[0], out[1], out[2], out[3]);
                    dst.copy_from_slice(&f32x4_to_f16x4(lane));
                }
                return;
            }
        }
    }
    write_pixel_color_slow(
        state,
        target,
        idx,
        i,
        r.to_bits(),
        g.to_bits(),
        b.to_bits(),
        a.to_bits(),
    );
}

/// Commits a fragment that already passed the tests: stencil zpass, depth, and color.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth: f32,
    front: bool,
    colors: &[[f32; 4]; MAX_MRT_OUTPUTS],
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, depth, front);
    for (i, color) in colors.iter().enumerate().take(color_count) {
        write_pixel_color(
            state, target, idx, i, color[0], color[1], color[2], color[3],
        );
    }
}

/// Single-output untiled commit: scalar color, outlined so its slice checks stay out.
/// Floats arrive as bits so the entry stack check keeps no XMM argument live.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_one(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    depth_bits: u32,
    front: bool,
    r_bits: u32,
    g_bits: u32,
    b_bits: u32,
    a_bits: u32,
    color_count: usize,
) {
    write_pixel_planes(state, target, idx, f32::from_bits(depth_bits), front);
    if color_count != 0 {
        write_pixel_color(
            state,
            target,
            idx,
            0,
            f32::from_bits(r_bits),
            f32::from_bits(g_bits),
            f32::from_bits(b_bits),
            f32::from_bits(a_bits),
        );
    }
}

/// One color output of one batch lane, as scalar channels with no array in the caller.
#[inline(always)]
pub(super) fn batch_out_rgba(batch: &Batch, o: usize, lane: usize) -> (f32, f32, f32, f32) {
    let Some(row) = batch.outs.get(o) else {
        return (0.0, 0.0, 0.0, 0.0);
    };
    (
        lane16_of(&row[0], lane),
        lane16_of(&row[1], lane),
        lane16_of(&row[2], lane),
        lane16_of(&row[3], lane),
    )
}

/// One attachment write, outlined so `write_pixel_mrt` keeps one copy of the path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn write_pixel_att(
    state: &DrawState,
    target: &mut RenderTarget,
    idx: usize,
    i: usize,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) {
    write_pixel_color(state, target, idx, i, r, g, b, a);
}

/// One `Rgba32F` row pair at `top`, with one bounds check for the whole pair.
#[inline(always)]
fn row_pair8(floats: &mut [f32], top: usize) -> Option<&mut [f32; 8]> {
    <&mut [f32; 8]>::try_from(floats.get_mut(top..top + 8)?).ok()
}

/// Splits a pre-sliced eight-float pair into its two four-float pixel slots.
#[inline(always)]
fn split_pair8(dst: &mut [f32; 8]) -> Option<(&mut [f32; 4], &mut [f32; 4])> {
    let (lo, hi) = dst.split_at_mut(4);
    Some((
        <&mut [f32; 4]>::try_from(lo).ok()?,
        <&mut [f32; 4]>::try_from(hi).ok()?,
    ))
}

/// Writes two pixels of one `Rgba32F` row from a shared `Lane4` colour, with one bounds
/// check per row; the split `[f32; 4]` assignments lower to two `v128.store`s.
#[inline(always)]
pub(super) fn store_f32_row_pair(floats: &mut [f32], top: usize, color: Lane4) {
    let Some(dst) = row_pair8(floats, top) else {
        return;
    };
    store_f32_pair8(dst, color);
}

/// Writes two pixels of one `Rgba32F` row into a pre-sliced pair, from a `Lane4` colour.
#[inline(always)]
pub(super) fn store_f32_pair8(dst: &mut [f32; 8], color: Lane4) {
    let Some((lo, hi)) = split_pair8(dst) else {
        return;
    };
    let px = color.to_f32s();
    *lo = px;
    *hi = px;
}

/// Writes two distinct pixels of one `Rgba32F` row with one bounds check for the row.
#[inline(always)]
pub(super) fn store_f32_row_pair2(
    floats: &mut [f32],
    top: usize,
    first: [f32; 4],
    second: [f32; 4],
) {
    let Some(dst) = row_pair8(floats, top) else {
        return;
    };
    let Some((lo, hi)) = split_pair8(dst) else {
        return;
    };
    *lo = first;
    *hi = second;
}

/// Adds a shared pixel colour to two pixels of one `Rgba32F` row, replacing alpha with
/// `one` where `mask` is set. One bounds check per row and one vector add per pixel.
#[inline(always)]
pub(super) fn add_f32_row_pair(
    floats: &mut [f32],
    top: usize,
    color: Lane4,
    mask: Lane4,
    one: Lane4,
) {
    let Some(dst) = row_pair8(floats, top) else {
        return;
    };
    add_f32_pair8(dst, color, mask, one);
}

/// Adds a shared pixel colour to a pre-sliced `Rgba32F` row pair, replacing alpha with
/// `one` where `mask` is set. One vector add per pixel.
#[inline(always)]
pub(super) fn add_f32_pair8(dst: &mut [f32; 8], color: Lane4, mask: Lane4, one: Lane4) {
    let Some((lo, hi)) = split_pair8(dst) else {
        return;
    };
    for slot in [lo, hi] {
        let cur = Lane4::from_f32s(slot[0], slot[1], slot[2], slot[3]);
        *slot = Lane4::select(mask, one, color.add(cur)).to_f32s();
    }
}

/// Writes two adjacent depth values of one row, with one bounds check for the pair.
#[inline(always)]
pub(super) fn store_depth_row2(buf: &mut [f32], top: usize, z0: f32, z1: f32) {
    let Some(dst) = buf.get_mut(top..top + 2) else {
        return;
    };
    let Ok(dst) = <&mut [f32; 2]>::try_from(dst) else {
        return;
    };
    *dst = [z0, z1];
}
