// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let m = u32x4_max(u32x4_max(sr.0, sg.0), u32x4_max(sb.0, sa.0));
    Lane4(u32x4_le(m, i32x4_splat(0x3f80_0000))).mask_all()
}

/// True when every lane of four source channel quads lies in `0..=1`.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn src_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let rs = sr.to_f32s();
    let gs = sg.to_f32s();
    let bs = sb.to_f32s();
    let as_ = sa.to_f32s();
    (0..4).all(|i| {
        [rs[i], gs[i], bs[i], as_[i]]
            .iter()
            .all(|&v| (0.0..=1.0).contains(&v))
    })
}

/// Fixed-point blend families the scalar parity test mirrors.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlendFixedKind {
    SrcAlpha { alpha_one: bool },
    Premult,
    SrcAlphaOne { alpha: SrcAlphaOneAlpha },
}

/// Maps a fast blend kind to its fixed-point family, or `None` for the other formulas.
#[cfg(test)]
#[inline(always)]
pub(super) fn blend_fixed_kind(kind: BlendFastKind) -> Option<BlendFixedKind> {
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => Some(BlendFixedKind::SrcAlpha { alpha_one }),
        BlendFastKind::Premult => Some(BlendFixedKind::Premult),
        BlendFastKind::SrcAlphaOne { alpha } => Some(BlendFixedKind::SrcAlphaOne { alpha }),
        _ => None,
    }
}

/// Exact `round(x / 255)` for `0..=65025` in fixed point, matching the SIMD pair helper.
#[cfg(test)]
#[inline(always)]
pub(super) fn fp_div255_scalar(x: u32) -> u32 {
    let r = x + 128;
    (r + (r >> 8)) >> 8
}

/// Scalar mirror of the `u16x8` fixed-point blend; used by the parity test on every target.
#[cfg(test)]
pub(super) fn blend_fixed_pixel(kind: BlendFixedKind, src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let a = u32::from(src[3]);
    let inv = 255 - a;
    let mut out = [0u8; 4];
    match kind {
        BlendFixedKind::SrcAlpha { alpha_one } => {
            for (c, slot) in out.iter_mut().enumerate() {
                let x = u32::from(src[c]) * a + u32::from(dst[c]) * inv;
                *slot = fp_div255_scalar(x) as u8;
            }
            if alpha_one {
                out[3] = fp_div255_scalar(255 * a + u32::from(dst[3]) * inv) as u8;
            }
        }
        BlendFixedKind::Premult => {
            for (c, slot) in out.iter_mut().enumerate() {
                let v = u32::from(src[c]) + fp_div255_scalar(u32::from(dst[c]) * inv);
                *slot = v.min(255) as u8;
            }
        }
        BlendFixedKind::SrcAlphaOne { alpha } => {
            for c in 0..3 {
                let v = fp_div255_scalar(u32::from(src[c]) * a) + u32::from(dst[c]);
                out[c] = v.min(255) as u8;
            }
            let sa = match alpha {
                SrcAlphaOneAlpha::SrcAlpha => a,
                SrcAlphaOneAlpha::One => 255,
                SrcAlphaOneAlpha::Keep => 0,
            };
            let v = fp_div255_scalar(sa * a) + u32::from(dst[3]);
            out[3] = v.min(255) as u8;
        }
    }
    out
}

/// Fixed-point blend family codes used by the cached fixed-point path.
pub(super) const FIXED_SRC_ALPHA: u8 = 0;
pub(super) const FIXED_SRC_ALPHA_ONE_ALPHA: u8 = 1;
pub(super) const FIXED_PREMULT: u8 = 2;
pub(super) const FIXED_SRC_ALPHA_ONE: u8 = 3;
pub(super) const FIXED_SRC_ALPHA_ONE_ALPHA_ONE: u8 = 4;
pub(super) const FIXED_SRC_ALPHA_ONE_KEEP: u8 = 5;

/// Narrows a packed quad of four RGBA8 pixels into per-pixel byte arrays.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn quad_bytes(v: v128) -> [[u8; 4]; 4] {
    [
        (i32x4_extract_lane::<0>(v) as u32).to_le_bytes(),
        (i32x4_extract_lane::<1>(v) as u32).to_le_bytes(),
        (i32x4_extract_lane::<2>(v) as u32).to_le_bytes(),
        (i32x4_extract_lane::<3>(v) as u32).to_le_bytes(),
    ]
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    let clamp_lane = |v: Lane4| -> v128 {
        let scaled = v.mul(Lane4::splat_f32(255.0)).add(Lane4::splat_f32(0.5));
        let i = trunc_i32_bounded_v128(scaled.0);
        i32x4_min(i, i32x4_splat(255))
    };
    let ri = clamp_lane(r);
    let gi = clamp_lane(g);
    let bi = clamp_lane(b);
    let ai = clamp_lane(a);
    let rgba = v128_or(
        v128_or(ri, i32x4_shl(gi, 8)),
        v128_or(i32x4_shl(bi, 16), i32x4_shl(ai, 24)),
    );
    quad_bytes(rgba)
}

/// Packs four finite channel quads (each lane in `0..=2`) into RGBA8 pixels.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn pack_rgba8_quad_finite(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> [[u8; 4]; 4] {
    pack_rgba8_quad(r, g, b, a)
}

/// Clamps additive canvas blend outputs into the scalar `pack_u8` range before packing.
#[inline(always)]
pub(super) fn clamp_blend_channels(
    kind: BlendFastKind,
    r: Lane4,
    g: Lane4,
    b: Lane4,
    a: Lane4,
) -> (Lane4, Lane4, Lane4, Lane4) {
    if kind.needs_unit_clamp() {
        let zero = Lane4::zero();
        let one = Lane4::splat_f32(1.0);
        (
            r.max(zero).min(one),
            g.max(zero).min(one),
            b.max(zero).min(one),
            a.max(zero).min(one),
        )
    } else {
        (r, g, b, a)
    }
}

/// Float fast blend for a cached quad, outlined so the fixed-point path stays small.
#[inline(never)]
pub(super) fn blend_cached_float_fast_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    let (or_, og, ob, oa) = clamp_blend_channels(kind, or_, og, ob, oa);
    pack_rgba8_quad_finite(or_, og, ob, oa)
}

/// Exact cached blend for a quad whose source channels all lie in `0..=1`.
#[inline(always)]
pub(super) fn blend_cached_fast_quad(
    kind: BlendFastKind,
    fixed: bool,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> Option<[[u8; 4]; 4]> {
    if matches!(
        kind,
        BlendFastKind::None | BlendFastKind::SrcAlphaAlphaReverse
    ) || !src_lanes_in_unit(sr, sg, sb, sa)
    {
        return None;
    }
    let _ = fixed;
    Some(blend_cached_float_fast_quad(kind, sr, sg, sb, sa, dst))
}

/// Float fallback for cached blend quads whose source is outside the in-range fast set.
#[cold]
#[inline(never)]
pub(super) fn blend_cached_float_quad(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dst: [[u8; 4]; 4],
) -> [[u8; 4]; 4] {
    let [dr, dg, db, da] = Lane4::transpose4([
        Lane4::from_u8x4(dst[0]),
        Lane4::from_u8x4(dst[1]),
        Lane4::from_u8x4(dst[2]),
        Lane4::from_u8x4(dst[3]),
    ]);
    let (or_, og, ob, oa) = blend_fast_color(kind, sr, sg, sb, sa, dr, dg, db, da);
    pack_rgba8_quad(or_, og, ob, oa)
}

/// Writes one masked quad of depth values into the tile cache; returns its dirty rows.
#[inline(always)]
fn cache_write_depth_quad(cache: &mut TileCache, qm: u32, ats: [usize; 4], zs: [f32; 4]) -> u32 {
    if qm == 0xF {
        for (at, z) in ats.iter().zip(zs) {
            cache.depth[*at] = z;
        }
        return row_mask(ats[0]) | row_mask(ats[2]);
    }
    let mut dirty = 0u32;
    for (li, &at) in ats.iter().enumerate() {
        if qm & (1 << li) != 0 {
            cache.depth[at] = zs[li];
            dirty |= row_mask(at);
        }
    }
    dirty
}

/// Blends one cached quad from the source lanes, stores its live pixels, and returns dirty
/// rows. `fixed` is kept for the fixed-point entry point's call signature.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_quad_store(
    kind: BlendFastKind,
    fixed: bool,
    cache: &mut TileCache,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    idx: usize,
    qm: u32,
    alpha_or: u32,
    alpha_pair: u64,
) -> u32 {
    let ats = [
        idx,
        (idx + 1) & TILE_MASK,
        (idx + TILE_STRIDE) & TILE_MASK,
        (idx + TILE_STRIDE + 1) & TILE_MASK,
    ];
    let _ = alpha_pair;
    let dst = [
        cache.color[ats[0]],
        cache.color[ats[1]],
        cache.color[ats[2]],
        cache.color[ats[3]],
    ];
    let blended = match blend_cached_fast_quad(kind, fixed, sr, sg, sb, sa, dst) {
        Some(px) => px,
        None => blend_cached_float_quad(kind, sr, sg, sb, sa, dst),
    };
    if qm == 0xF {
        for (i, &at) in ats.iter().enumerate() {
            cache.color[at] = or_packed_px(blended[i], alpha_or);
        }
        return row_mask(ats[0]) | row_mask(ats[2]);
    }
    let mut dirty = 0u32;
    for (li, &at) in ats.iter().enumerate() {
        if qm & (1 << li) != 0 {
            cache.color[at] = or_packed_px(blended[li], alpha_or);
            dirty |= row_mask(at);
        }
    }
    dirty
}

/// Blend loop for the tile cache: one SIMD formula per quad with the destination read and
/// written in place so painter's order survives. `depth_test` re-tests and optionally
/// writes depth in quad order before blending.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blend_cached_loop(
    batch: &Batch,
    cache: &mut TileCache,
    tile: Rect,
    write_mask: u32,
    kind: BlendFastKind,
    fixed: bool,
    alpha_or: u32,
    depth_test: bool,
    write_depth: bool,
    func: CompareFunc,
) {
    let mut dirty_c = 0u32;
    let mut dirty_d = 0u32;
    let alpha_pair = (u64::from(alpha_or) << 32) | u64::from(alpha_or);
    for q in 0..batch.quads {
        let ql = q & QUAD_MASK;
        let mut qm = (write_mask >> (ql * 4)) & 0xF;
        if qm == 0 {
            continue;
        }
        let px0 = batch.qx[ql];
        let py0 = batch.qy[ql];
        let idx = (((py0 - tile.y) * TILE_STRIDE as i32 + (px0 - tile.x)) as usize) & TILE_MASK;
        if depth_test {
            let ats = [
                idx,
                (idx + 1) & TILE_MASK,
                (idx + TILE_STRIDE) & TILE_MASK,
                (idx + TILE_STRIDE + 1) & TILE_MASK,
            ];
            let zl = sanitize_depth_lane(batch.depth[ql]);
            // A discard draw deferred its depth test to this flush; the others re-check
            // against the same cache values early-Z saw, so both stay bit-identical.
            let cur = Lane4::from_f32s(
                cache.depth[ats[0]],
                cache.depth[ats[1]],
                cache.depth[ats[2]],
                cache.depth[ats[3]],
            );
            let pass = match func {
                CompareFunc::Less => zl.lt(cur),
                CompareFunc::Lequal => zl.le(cur),
                CompareFunc::Equal => zl.eq(cur),
                CompareFunc::Greater => zl.gt(cur),
                CompareFunc::Gequal => zl.ge(cur),
                _ => Lane4::all_ones(),
            };
            qm &= pass.bitmask();
            if qm == 0 {
                continue;
            }
            if write_depth {
                dirty_d |= cache_write_depth_quad(cache, qm, ats, zl.to_f32s());
            }
        }
        dirty_c |= blend_cached_quad_store(
            kind,
            fixed,
            cache,
            batch.outs[0][0].0[ql],
            batch.outs[0][1].0[ql],
            batch.outs[0][2].0[ql],
            batch.outs[0][3].0[ql],
            idx,
            qm,
            alpha_or,
            alpha_pair,
        );
    }
    cache.dirty_color |= dirty_c;
    cache.dirty_depth |= dirty_d;
}

impl<'a> Raster<'a> {
    /// Runtime-indexed blend flush dispatch so the fixed-point families and the generic
    /// float/canvas loop stay out of the hot opaque path.
    #[inline(never)]
    pub(super) fn flush_alpha_blend_cached(&mut self, write_mask: u32) {
        BLEND_CACHED_FLUSH[6](self, write_mask);
    }

    /// 4-wide alpha blend into the loaded tile cache: one SIMD formula per quad, with
    /// destination pixels read and written in place so painter's order survives.
    #[inline(never)]
    pub(super) fn flush_alpha_blend_cached_impl<const FIXED: bool, const KIND: u8>(
        &mut self,
        write_mask: u32,
    ) {
        let tile = *self.tile;
        let kind = self.blend_fast;
        let depth_test = self.flush_depth_test;
        let write_depth = self.flush_write_depth;
        let func = self.flush_depth_func;
        let alpha_or = self.flush_alpha_or;
        if self.cache.is_none() {
            return;
        }
        let mut rows = 0u32;
        for q in 0..self.batch.quads {
            let ql = q & QUAD_MASK;
            let qm = (write_mask >> (ql * 4)) & 0xF;
            if qm != 0 {
                rows |= quad_row_mask(self.batch.qy[ql], tile.y, qm);
            }
        }
        self.ensure_color_rows(rows);
        let batch = &*self.batch;
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        // With no depth write the batch cannot change depth, so the caller's early-Z
        // mask is final and the depth loop's re-test is redundant. Only a draw that
        // writes depth re-tests in quad order.
        let depth_loop = depth_test && write_depth;
        let _ = KIND;
        blend_cached_loop(
            batch,
            cache,
            tile,
            write_mask,
            kind,
            FIXED,
            alpha_or,
            depth_loop,
            write_depth,
            func,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_cache() -> TileCache {
        let mut cache = TileCache::default();
        for (i, px) in cache.color.iter_mut().enumerate() {
            let n = i as u8;
            *px = [
                n.wrapping_mul(7).wrapping_add(3),
                n.wrapping_mul(13).wrapping_add(5),
                n.wrapping_mul(29).wrapping_add(11),
                n.wrapping_mul(17).wrapping_add(19),
            ];
        }
        cache
    }

    fn channels(pixels: [[f32; 4]; 4]) -> [Lane4; 4] {
        core::array::from_fn(|c| {
            Lane4::from_f32s(pixels[0][c], pixels[1][c], pixels[2][c], pixels[3][c])
        })
    }

    fn expected_blend<const FIXED: bool>(
        fast_kind: BlendFastKind,
        fixed_kind: BlendFixedKind,
        ch: [Lane4; 4],
        dst: [[u8; 4]; 4],
    ) -> [[u8; 4]; 4] {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            if FIXED && src_lanes_in_unit(ch[0], ch[1], ch[2], ch[3]) {
                let r = ch[0].to_f32s();
                let g = ch[1].to_f32s();
                let b = ch[2].to_f32s();
                let a = ch[3].to_f32s();
                return core::array::from_fn(|i| {
                    let src = [pack_u8(r[i]), pack_u8(g[i]), pack_u8(b[i]), pack_u8(a[i])];
                    blend_fixed_pixel(fixed_kind, src, dst[i])
                });
            }
        }
        let _ = (FIXED, fixed_kind);
        blend_cached_float_quad(fast_kind, ch[0], ch[1], ch[2], ch[3], dst)
    }

    fn quad_ats(tile: Rect, qx: i32, qy: i32) -> [usize; 4] {
        let idx = (((qy - tile.y) * TILE_STRIDE as i32 + (qx - tile.x)) as usize) & TILE_MASK;
        [
            idx,
            (idx + 1) & TILE_MASK,
            (idx + TILE_STRIDE) & TILE_MASK,
            (idx + TILE_STRIDE + 1) & TILE_MASK,
        ]
    }

    fn expected_dirty(ats: [usize; 4], mask: u32) -> u32 {
        if mask == 0xF {
            row_mask(ats[0]) | row_mask(ats[2])
        } else {
            let mut dirty = 0u32;
            for (i, &at) in ats.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    dirty |= row_mask(at);
                }
            }
            dirty
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_loop_case<const FIXED: bool>(
        fast_kind: BlendFastKind,
        fixed_kind: BlendFixedKind,
        tile: Rect,
        qx: i32,
        qy: i32,
        mask: u32,
        src_pixels: [[f32; 4]; 4],
        alpha_or: u32,
    ) {
        let mut batch = Batch {
            quads: 1,
            ..Default::default()
        };
        batch.qx[0] = qx;
        batch.qy[0] = qy;
        let ch = channels(src_pixels);
        for (c, lane) in ch.iter().enumerate() {
            batch.outs[0][c].0[0] = *lane;
        }
        let mut cache = base_cache();
        let before = cache.color;
        blend_cached_loop(
            &batch,
            &mut cache,
            tile,
            mask,
            fast_kind,
            FIXED,
            alpha_or,
            false,
            false,
            CompareFunc::Always,
        );
        let ats = quad_ats(tile, qx, qy);
        let dst = [
            before[ats[0]],
            before[ats[1]],
            before[ats[2]],
            before[ats[3]],
        ];
        let blended = expected_blend::<FIXED>(fast_kind, fixed_kind, ch, dst);
        let mut expected = before;
        if mask == 0xF {
            for (i, &at) in ats.iter().enumerate() {
                expected[at] = or_packed_px(blended[i], alpha_or);
            }
        } else {
            for (i, &at) in ats.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    expected[at] = or_packed_px(blended[i], alpha_or);
                }
            }
        }
        assert_eq!(
            cache.color, expected,
            "tile={tile:?} q=({qx},{qy}) mask={mask:#x}"
        );
        assert_eq!(
            cache.dirty_color,
            expected_dirty(ats, mask),
            "dirty tile={tile:?} q=({qx},{qy}) mask={mask:#x}"
        );
    }

    fn run_all_kinds(
        tile: Rect,
        qx: i32,
        qy: i32,
        mask: u32,
        src_pixels: [[f32; 4]; 4],
        alpha_or: u32,
    ) {
        let src_alpha = BlendFastKind::SrcAlpha { alpha_one: false };
        let src_alpha_one = BlendFastKind::SrcAlpha { alpha_one: true };
        let src_alpha_fixed = BlendFixedKind::SrcAlpha { alpha_one: false };
        let src_alpha_one_fixed = BlendFixedKind::SrcAlpha { alpha_one: true };
        check_loop_case::<false>(
            src_alpha,
            src_alpha_fixed,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false>(
            src_alpha_one,
            src_alpha_one_fixed,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false>(
            BlendFastKind::Premult,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true>(
            src_alpha,
            src_alpha_fixed,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true>(
            src_alpha_one,
            src_alpha_one_fixed,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<true>(
            BlendFastKind::Premult,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
        check_loop_case::<false>(
            BlendFastKind::OneOne,
            BlendFixedKind::Premult,
            tile,
            qx,
            qy,
            mask,
            src_pixels,
            alpha_or,
        );
    }

    fn source_sets() -> [[[f32; 4]; 4]; 4] {
        [
            [
                [0.25, 0.5, 0.75, 0.0],
                [0.0, 1.0, 0.5, 1.0],
                [0.8, 0.1, 0.2, 0.5],
                [1.0, 0.0, 0.3, 1.0 / 255.0],
            ],
            [[0.0, 0.0, 0.0, 0.0]; 4],
            [
                [0.2, 0.4, 0.6, 1.0],
                [0.9, 0.1, 0.8, 1.0],
                [0.0, 0.0, 0.0, 1.0],
                [1.0, 1.0, 1.0, 1.0],
            ],
            [
                [0.2, 0.3, 0.4, 0.0],
                [0.7, 0.6, 0.5, 0.0],
                [0.1, 0.9, 0.2, 0.0],
                [0.4, 0.8, 0.6, 0.0],
            ],
        ]
    }

    #[test]
    fn cached_nodepth_loop_full_quad_matches_reference_at_tile_edges() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let positions = [
            (0, 0),
            (2, 4),
            (30, 30),
            (31, 30),
            (30, 31),
            (31, 31),
            (0, 31),
            (-1, 0),
            (0, -1),
        ];
        for (pi, &(qx, qy)) in positions.iter().enumerate() {
            for (si, src) in source_sets().into_iter().enumerate() {
                let alpha_or = if (pi + si) & 1 == 0 { 0 } else { 0xFF00_0000 };
                run_all_kinds(tile, qx, qy, 0xF, src, alpha_or);
            }
        }
    }

    #[test]
    fn cached_nodepth_loop_partial_masks_match_reference() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        for mask in 0..=0xE {
            for (qx, qy) in [(2, 4), (30, 30), (31, 30), (30, 31), (31, 31)] {
                run_all_kinds(tile, qx, qy, mask, src, 0);
            }
        }
        run_all_kinds(tile, 2, 4, 0, src, 0xFF00_0000);
    }

    #[test]
    fn cached_nodepth_loop_tile_offset_matches_reference() {
        let tile = Rect {
            x: 32,
            y: 64,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        for (qx, qy) in [(34, 66), (62, 94), (63, 95), (32, 95), (31, 64)] {
            for mask in [0x1, 0x5, 0xA, 0xF] {
                run_all_kinds(tile, qx, qy, mask, src, 0);
            }
        }
    }

    #[test]
    fn cached_nodepth_loop_batch_slots_match_reference() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let src = source_sets()[0];
        let positions = [(2, 2), (10, 6), (20, 12), (28, 28)];
        let masks = [0xFu32, 0x5, 0xA, 0x3];
        let mut batch = Batch {
            quads: positions.len(),
            ..Default::default()
        };
        let ch = channels(src);
        for (ql, &(qx, qy)) in positions.iter().enumerate() {
            batch.qx[ql] = qx;
            batch.qy[ql] = qy;
            for (c, lane) in ch.iter().enumerate() {
                batch.outs[0][c].0[ql] = *lane;
            }
        }
        let write_mask = masks
            .iter()
            .enumerate()
            .fold(0u32, |acc, (ql, &m)| acc | (m << (ql * 4)));
        let cases = [
            (
                false,
                BlendFastKind::SrcAlpha { alpha_one: false },
                BlendFixedKind::SrcAlpha { alpha_one: false },
            ),
            (true, BlendFastKind::Premult, BlendFixedKind::Premult),
            (false, BlendFastKind::OneOne, BlendFixedKind::Premult),
        ];
        for (fixed, fast_kind, fixed_kind) in cases {
            let mut cache = base_cache();
            let before = cache.color;
            blend_cached_loop(
                &batch,
                &mut cache,
                tile,
                write_mask,
                fast_kind,
                fixed,
                0,
                false,
                false,
                CompareFunc::Always,
            );
            let mut expected = before;
            let mut dirty = 0u32;
            for (ql, &(qx, qy)) in positions.iter().enumerate() {
                let ats = quad_ats(tile, qx, qy);
                let dst = [
                    before[ats[0]],
                    before[ats[1]],
                    before[ats[2]],
                    before[ats[3]],
                ];
                let blended = if fixed {
                    expected_blend::<true>(fast_kind, fixed_kind, ch, dst)
                } else {
                    expected_blend::<false>(fast_kind, fixed_kind, ch, dst)
                };
                let mask = masks[ql];
                for (i, &at) in ats.iter().enumerate() {
                    if mask & (1 << i) != 0 {
                        expected[at] = or_packed_px(blended[i], 0);
                    }
                }
                dirty |= expected_dirty(ats, mask);
            }
            assert_eq!(cache.color, expected, "fixed={fixed} kind={fast_kind:?}");
            assert_eq!(cache.dirty_color, dirty, "fixed={fixed} kind={fast_kind:?}");
        }
    }
}
