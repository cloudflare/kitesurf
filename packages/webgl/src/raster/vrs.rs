// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{i32x4_shuffle, i64x2_extract_lane};

/// Intersects the covered and early-Z bytes of one packed VRS quad mask.
#[inline(always)]
pub(super) fn vrs_mask_ok(pair: u16) -> u32 {
    u32::from((pair & (pair >> 8)) & 0xFF)
}

/// Four-lane depth sanitize returning the sanitized lanes and their finite lane mask.
/// A finite lane clamps to `0..=1`, while NaN and infinities become `1.0`; `z - z` is
/// NaN only for those non-finite inputs, so the finite test needs no absolute-value or
/// infinity constants.
#[inline(always)]
fn sanitize_depth_lane_finite(z: Lane4) -> (Lane4, Lane4) {
    let one = Lane4::splat_f32(1.0);
    let diff = z.sub(z);
    let finite = diff.eq(diff);
    let clamped = z.max(Lane4::zero()).min(one);
    (Lane4::select(finite, clamped, one), finite)
}

/// Four-lane depth sanitize plus a bitmask of non-finite input lanes.
#[inline(always)]
fn sanitize_depth_lane_checked(z: Lane4) -> (Lane4, u32) {
    let (zl, finite) = sanitize_depth_lane_finite(z);
    (zl, (!finite.bitmask()) & 0xF)
}

/// Four-lane depth sanitize without the non-finite lane mask; see `sanitize_depth_lane_checked`.
#[inline(always)]
fn sanitize_depth_lane_plain(z: Lane4) -> Lane4 {
    let one = Lane4::splat_f32(1.0);
    let diff = z.sub(z);
    let finite = diff.eq(diff);
    let clamped = z.max(Lane4::zero()).min(one);
    Lane4::select(finite, clamped, one)
}

impl Default for VrsConsts {
    fn default() -> Self {
        Self {
            ea: [Lane4::zero(); 3],
            eb: [Lane4::zero(); 3],
            ec: [Lane4::zero(); 3],
            eth: [Lane4::zero(); 3],
            zc: [Lane4::zero(); 3],
            inv_area: Lane4::zero(),
        }
    }
}

/// All-zero fragment builtins; `Lane16::zero()` is not `const`, so this runs once per batch.
pub(super) fn zero_builtins() -> FragmentBuiltins {
    FragmentBuiltins {
        frag_coord_x: Lane16::zero(),
        frag_coord_y: Lane16::zero(),
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::zero(),
        front_facing: Lane16::zero(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    }
}

impl Default for Batch {
    fn default() -> Self {
        Self {
            qx: [0; QUADS_PER_BATCH],
            qy: [0; QUADS_PER_BATCH],
            depth: [Lane4::zero(); QUADS_PER_BATCH],
            inv_w: [Lane4::zero(); QUADS_PER_BATCH],
            frag_x: [Lane4::zero(); QUADS_PER_BATCH],
            frag_y: [Lane4::zero(); QUADS_PER_BATCH],
            pc_x: [Lane4::zero(); QUADS_PER_BATCH],
            pc_y: [Lane4::zero(); QUADS_PER_BATCH],
            cov: 0,
            early_ok: 0,
            front: true,
            quads: 0,
            multi_tri: false,
            quad_keys: [0; QUADS_PER_BATCH],
            vrs_quads: 0,
            vrs_rows: 0,
            rows: 0,
            vrs_pos: [0; VRS_QUADS],
            vrs_mask: [0; VRS_QUADS],
            vrs_depth: [Lane4::zero(); VRS_QUADS],
            vrs_c1: [0.0; 4],
            vrs_c2: [0.0; 4],
            vrs_stage_c1: [0.0; 4],
            vrs_stage_c2: [0.0; 4],
            vrs_stage_start: 0,
            vrs_stage_len: 0,
            vrs_du_dx: Lane16::zero(),
            vrs_du_dy: Lane16::zero(),
            vrs_dv_dx: Lane16::zero(),
            vrs_dv_dy: Lane16::zero(),
            fs_in: Vec::new(),
            outs: [[Lane16::zero(); 4]; MAX_OUTS],
            tape_regs: [Lane16::zero(); 32],
            builtins: Box::new(zero_builtins()),
            zero_builtins: Box::new(zero_builtins()),
            gale_descs: Box::new([GaleTex2DDesc::default(); GALE_MAX_TEX2D_UNITS]),
            gale_cube_descs: Box::new([GaleCubeDesc::default(); GALE_MAX_CUBE_UNITS]),
            line_a: [0.0; MAX_VERTEX_FLOATS],
            line_b: [0.0; MAX_VERTEX_FLOATS],
            line_vary: [0.0; MAX_VARYING_SLOTS],
            affine_row: [Lane4::zero(); MAX_VARYING_SLOTS],
            affine_base: [0.0; MAX_VARYING_SLOTS],
            affine_dx: [0.0; MAX_VARYING_SLOTS],
            affine_dy: [0.0; MAX_VARYING_SLOTS],
            affine_col_w2: [Lane4::zero(); AFFINE_COLS],
            affine_col_pw2: [Lane4::zero(); AFFINE_COLS],
            line_last: [(i32::MIN, i32::MIN); 16],
            #[cfg(test)]
            last_line_batched: false,
        }
    }
}

impl Batch {
    pub(super) fn reset(&mut self, stride: usize) {
        self.quads = 0;
        self.vrs_quads = 0;
        self.vrs_rows = 0;
        self.rows = 0;
        self.vrs_stage_start = 0;
        self.vrs_stage_len = 0;
        self.cov = 0;
        self.early_ok = 0;
        self.front = true;
        self.multi_tri = false;
        // Only `draw_points` fills these; every other draw must see zero `gl_PointCoord`.
        self.pc_x = [Lane4::zero(); QUADS_PER_BATCH];
        self.pc_y = [Lane4::zero(); QUADS_PER_BATCH];
        if self.fs_in.len() != stride {
            self.fs_in.resize(stride, Lane16::zero());
        }
        for slot in &mut self.fs_in {
            *slot = Lane16::zero();
        }
    }

    /// True when a queued quad starts at `(qx, qy)`; forces a flush to keep overdraw order.
    #[inline(always)]
    pub(super) fn has_quad(&self, qx: i32, qy: i32) -> bool {
        // `quads` never exceeds the array, and `min` proves that to the slice check.
        let queued = self.quads.min(QUADS_PER_BATCH);
        self.quad_keys[..queued].contains(&quad_key(qx, qy))
    }

    /// True when a queued variable-rate quad starts at `(qx, qy)`.
    #[inline(always)]
    pub(super) fn vrs_has_quad(&self, qx: i32, qy: i32) -> bool {
        let queued = self.vrs_quads.min(VRS_QUADS);
        self.vrs_pos[..queued]
            .iter()
            .any(|&p| unpack_vrs_origin(p) == [qx, qy])
    }
}

/// Packs one VRS quad origin into a single word: `qx` low, `qy` high.
#[inline(always)]
pub(super) fn pack_vrs_origin(qx: i32, qy: i32) -> u64 {
    u64::from(qx as u32) | (u64::from(qy as u32) << 32)
}

/// Splits a packed VRS quad origin back into `[qx, qy]`.
#[inline(always)]
pub(super) fn unpack_vrs_origin(p: u64) -> [i32; 2] {
    [p as u32 as i32, (p >> 32) as u32 as i32]
}

/// Packs a quad origin into one exact key: `qx` in the high half, `qy` in the low half.
#[inline(always)]
pub(super) fn quad_key(qx: i32, qy: i32) -> u64 {
    ((qx as u32 as u64) << 32) | (qy as u32 as u64)
}

/// Extracts one lane's packed RGBA8 word from a slot's two `u64` halves.
#[inline(always)]
fn slot_word(lo: u64, hi: u64, lane: usize) -> u32 {
    let pair = if lane & 2 == 0 { lo } else { hi };
    (pair >> ((lane & 1) << 5)) as u32
}

/// AoS form of one VRS quad centre's fast blend: `src * mul + dst * factor`, or the
/// source operand for the component-wise `Min`/`Max` mode (`mode` 1/2). The source
/// colour is uniform across the quad, so the coefficients are built once per quad.
#[inline(always)]
pub(super) fn blend_fast_vrs_coeffs(
    kind: BlendFastKind,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
) -> (Lane4, Lane4, Lane4, u8) {
    let inv = 1.0 - a;
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => {
            let at = if alpha_one { a } else { a * a };
            (
                Lane4::from_f32s(r, g, b, at),
                Lane4::from_f32s(a, a, a, 1.0),
                Lane4::from_f32s(inv, inv, inv, inv),
                0,
            )
        }
        BlendFastKind::SrcAlphaKeepAlpha => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(a, a, a, 0.0),
            Lane4::from_f32s(inv, inv, inv, 1.0),
            0,
        ),
        BlendFastKind::SrcAlphaAlphaReverse => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(a, a, a, -1.0),
            Lane4::from_f32s(inv, inv, inv, inv),
            0,
        ),
        BlendFastKind::Premult => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(inv, inv, inv, inv),
            0,
        ),
        BlendFastKind::OneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::splat_f32(1.0),
            0,
        ),
        BlendFastKind::SrcAlphaOne { alpha } => {
            let at = match alpha {
                SrcAlphaOneAlpha::SrcAlpha => a * a,
                SrcAlphaOneAlpha::One => a,
                SrcAlphaOneAlpha::Keep => a * 0.0,
            };
            (
                Lane4::from_f32s(r * a, g * a, b * a, at),
                Lane4::splat_f32(1.0),
                Lane4::splat_f32(1.0),
                0,
            )
        }
        BlendFastKind::Multiply => (
            Lane4::zero(),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(r, g, b, a),
            0,
        ),
        // Mode `3` keeps the scalar multiply/add order with no fused multiply-add, so these
        // canvas families match `blend_rgba` bit for bit.
        BlendFastKind::SubtractOneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(-1.0, -1.0, -1.0, 1.0),
            3,
        ),
        BlendFastKind::ReverseSubtractOneOne => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(-1.0, -1.0, -1.0, 1.0),
            Lane4::splat_f32(1.0),
            3,
        ),
        BlendFastKind::ConstantAlpha(bits) => {
            let c = f32::from_bits(bits);
            let inv_c = 1.0 - c;
            (
                Lane4::from_f32s(r, g, b, a),
                Lane4::splat_f32(c),
                Lane4::splat_f32(inv_c),
                3,
            )
        }
        BlendFastKind::SrcColorSubtractAlpha => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::from_f32s(r, g, b, 1.0),
            Lane4::from_f32s(1.0 - r, 1.0 - g, 1.0 - b, a - 1.0),
            3,
        ),
        BlendFastKind::ConstantColorReverseAlpha(bits) => {
            let c = bits.map(f32::from_bits);
            (
                Lane4::from_f32s(r, g, b, a),
                Lane4::from_f32s(c[0], c[1], c[2], -1.0),
                Lane4::from_f32s(1.0, 1.0, 1.0, 1.0 - c[3]),
                3,
            )
        }
        BlendFastKind::Screen => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::splat_f32(1.0),
            Lane4::from_f32s(1.0 - r, 1.0 - g, 1.0 - b, inv),
            3,
        ),
        BlendFastKind::Min => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            1,
        ),
        BlendFastKind::Max => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            2,
        ),
        BlendFastKind::None => (
            Lane4::from_f32s(r, g, b, a),
            Lane4::zero(),
            Lane4::zero(),
            0,
        ),
    }
}

/// Updates one sanitized depth quad's Hi-Z block, outlined so the flush loop keeps no vectors.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vrs_depth_hiz(
    z0: f32,
    z1: f32,
    z2: f32,
    z3: f32,
    non_finite: u32,
    m: u32,
    px0: i32,
    py0: i32,
    tile_x: i32,
    tile_y: i32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    note_block_quad(
        hiz_written,
        hiz_written_z,
        px0,
        py0,
        tile_x,
        tile_y,
        z0,
        z1,
        z2,
        z3,
        non_finite,
        m,
    )
}

/// Commits one quad's full-resolution depth into the tile cache and updates Hi-Z tracking.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn vrs_depth_quad(
    depth: &mut [f32; TILE_PIXELS],
    z: Lane4,
    m: u32,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    px0: i32,
    py0: i32,
    tile_x: i32,
    tile_y: i32,
    track: bool,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let at0 = at0 & TILE_MASK;
    let at1 = at1 & TILE_MASK;
    let at2 = at2 & TILE_MASK;
    let at3 = at3 & TILE_MASK;
    let (zl, non_finite) = sanitize_depth_lane_masked(z);
    let zs = zl.to_f32s();
    let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
    if m == 0xF {
        depth[at0] = z0;
        depth[at1] = z1;
        depth[at2] = z2;
        depth[at3] = z3;
    } else {
        if m & 1 != 0 {
            depth[at0] = z0;
        }
        if m & 2 != 0 {
            depth[at1] = z1;
        }
        if m & 4 != 0 {
            depth[at2] = z2;
        }
        if m & 8 != 0 {
            depth[at3] = z3;
        }
    }
    track
        && vrs_depth_hiz(
            z0,
            z1,
            z2,
            z3,
            non_finite,
            m,
            px0,
            py0,
            tile_x,
            tile_y,
            hiz_written,
            hiz_written_z,
        )
}

/// Packs four finite channel quads into RGBA8 words with `alpha_or` forced into each word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_rgba8_slot_v128(r: Lane4, g: Lane4, b: Lane4, a: Lane4, alpha_or: u32) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    let px = v128_or(
        v128_or(pack_u8_lanes(r), i32x4_shl(pack_u8_lanes(g), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes(b), 16),
            i32x4_shl(pack_u8_lanes(a), 24),
        ),
    );
    #[cfg(not(target_feature = "relaxed-simd"))]
    let px = {
        let rg = i16x8_narrow_i32x4(pack_u8_lanes(r), pack_u8_lanes(g));
        let ba = i16x8_narrow_i32x4(pack_u8_lanes(b), pack_u8_lanes(a));
        let planar = u8x16_narrow_i16x8(rg, ba);
        i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar)
    };
    v128_or(px, i32x4_splat(alpha_or as i32))
}

/// Borrows two distinct rows of a 32-row table, wrapping the second row after row 31;
/// returns `None` when the rows alias or fall outside the table.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn split_row_pair<T>(rows: &mut [T], r0: usize, r1: usize) -> Option<(&mut T, &mut T)> {
    if r0 == r1 {
        return None;
    }
    let (lo, hi) = if r0 < r1 { (r0, r1) } else { (r1, r0) };
    let (head, tail) = rows.split_at_mut_checked(hi)?;
    let low = head.get_mut(lo)?;
    let high = tail.first_mut()?;
    Some(if r0 < r1 { (low, high) } else { (high, low) })
}

/// Loads four contiguous RGBA8 pixels at `at`; callers keep it inside the tile row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn load_color_pixels(color: &[[u8; 4]; TILE_PIXELS], at: usize) -> v128 {
    let at = at.min(TILE_PIXELS - 4);
    let flat = color.as_flattened();
    let off = at * 4;
    let Some(lo_raw) = flat.get(off..off + 8) else {
        return u64x2(0, 0);
    };
    let Some(hi_raw) = flat.get(off + 8..off + 16) else {
        return u64x2(0, 0);
    };
    let Ok(lo) = <&[u8; 8]>::try_from(lo_raw) else {
        return u64x2(0, 0);
    };
    let Ok(hi) = <&[u8; 8]>::try_from(hi_raw) else {
        return u64x2(0, 0);
    };
    u64x2(u64::from_le_bytes(*lo), u64::from_le_bytes(*hi))
}

/// Stores four contiguous RGBA8 pixels at `at`; callers keep it inside the tile row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_color_pixels(color: &mut [[u8; 4]; TILE_PIXELS], at: usize, v: v128) {
    let at = at.min(TILE_PIXELS - 4);
    let flat = color.as_flattened_mut();
    let off = at * 4;
    let lo = i64x2_extract_lane::<0>(v) as u64;
    let hi = i64x2_extract_lane::<1>(v) as u64;
    let Some(raw) = flat.get_mut(off..off + 8) else {
        return;
    };
    let Ok(dst) = <&mut [u8; 8]>::try_from(raw) else {
        return;
    };
    *dst = lo.to_le_bytes();
    let Some(raw) = flat.get_mut(off + 8..off + 16) else {
        return;
    };
    let Ok(dst) = <&mut [u8; 8]>::try_from(raw) else {
        return;
    };
    *dst = hi.to_le_bytes();
}

/// Loads two adjacent RGBA8 pixels at `at` as one little-endian word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn load_pixel_pair(color: &[[u8; 4]; TILE_PIXELS], at: usize) -> u64 {
    let at = at.min(TILE_PIXELS - 2);
    let flat = color.as_flattened();
    let off = at * 4;
    let Some(raw) = flat.get(off..off + 8) else {
        return 0;
    };
    let Ok(pair) = <&[u8; 8]>::try_from(raw) else {
        return 0;
    };
    u64::from_le_bytes(*pair)
}

/// Stores two adjacent RGBA8 pixels at `at` from one little-endian word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_pixel_pair(color: &mut [[u8; 4]; TILE_PIXELS], at: usize, word: u64) {
    let at = at.min(TILE_PIXELS - 2);
    let flat = color.as_flattened_mut();
    let off = at * 4;
    let Some(raw) = flat.get_mut(off..off + 8) else {
        return;
    };
    let Ok(dst) = <&mut [u8; 8]>::try_from(raw) else {
        return;
    };
    *dst = word.to_le_bytes();
}

/// Blends four contiguous RGBA8 pixels (`src4`) onto two tile rows at pixel offset `at`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_vrs_chunk_rows<const KIND: u8>(
    color: &mut [[u8; 4]; TILE_PIXELS],
    top_at: usize,
    bot_at: usize,
    src4: v128,
    alpha_or_v: v128,
) {
    let s_lo = u16x8_extend_low_u8x16(src4);
    let s_hi = u16x8_extend_high_u8x16(src4);
    let d0 = load_color_pixels(color, top_at);
    let d1 = load_color_pixels(color, bot_at);
    let (r0_lo, r1_lo) = blend_fixed_pair_u16_both::<KIND>(
        s_lo,
        u16x8_extend_low_u8x16(d0),
        u16x8_extend_low_u8x16(d1),
    );
    let (r0_hi, r1_hi) = blend_fixed_pair_u16_both::<KIND>(
        s_hi,
        u16x8_extend_high_u8x16(d0),
        u16x8_extend_high_u8x16(d1),
    );
    let out0 = v128_or(u8x16_narrow_i16x8(r0_lo, r0_hi), alpha_or_v);
    let out1 = v128_or(u8x16_narrow_i16x8(r1_lo, r1_hi), alpha_or_v);
    store_color_pixels(color, top_at, out0);
    store_color_pixels(color, bot_at, out1);
}

/// Stores one 16-byte color chunk at `off` in a tile row; the clamp folds the slice bounds.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_color_chunk(row: &mut [u8; 128], off: usize, v: v128) {
    let off = off.min(TILE_STRIDE * 4 - 16);
    let lo = i64x2_extract_lane::<0>(v) as u64;
    let hi = i64x2_extract_lane::<1>(v) as u64;
    row[off..off + 8].copy_from_slice(&lo.to_le_bytes());
    row[off + 8..off + 16].copy_from_slice(&hi.to_le_bytes());
}

/// Horizontal maximum of a sanitized depth quad's four lanes.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn lane4_max(v: Lane4) -> f32 {
    let swap = Lane4(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        0,
        1,
        2,
        3,
        12,
        13,
        14,
        15,
        8,
        9,
        10,
        11,
    >(v.0, v.0));
    let m = v.max(swap);
    let hi = Lane4(i8x16_shuffle::<
        8,
        9,
        10,
        11,
        12,
        13,
        14,
        15,
        0,
        1,
        2,
        3,
        4,
        5,
        6,
        7,
    >(m.0, m.0));
    m.max(hi).to_f32s()[0]
}

/// Horizontal maximum of the active lanes of a sanitized depth quad.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn active_lane_max(v: Lane4, m: u32) -> f32 {
    if m == 0xF {
        return lane4_max(v);
    }
    let active = Lane4::from_bits([
        0u32.wrapping_sub(m & 1),
        0u32.wrapping_sub((m >> 1) & 1),
        0u32.wrapping_sub((m >> 2) & 1),
        0u32.wrapping_sub((m >> 3) & 1),
    ]);
    lane4_max(Lane4::select(
        active,
        v,
        Lane4::splat_f32(f32::NEG_INFINITY),
    ))
}

/// Horizontal maximum of the active lanes of a sanitized depth quad.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn active_lane_max(v: Lane4, m: u32) -> f32 {
    let z = v.to_f32s();
    let mut bits = m;
    let mut max = f32::NEG_INFINITY;
    while bits != 0 {
        let li = (bits.trailing_zeros() as usize) & 3;
        bits &= bits - 1;
        if z[li] > max {
            max = z[li];
        }
    }
    max
}

/// Updates one sanitized quad's Hi-Z block and depth bound; `z` is clamped finite,
/// so only the sanitizer's `non_finite` lane bits can taint the bound. `(lx, ly)` is
/// the quad origin already made tile-local by the caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn note_block_quad_sanitized(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    lx: i32,
    ly: i32,
    z: Lane4,
    non_finite: u32,
    m: u32,
) -> bool {
    if (lx as u32) < (TILE_SIZE - 1) as u32
        && (ly as u32) < (TILE_SIZE - 1) as u32
        && (lx & 7) < 7
        && (ly & 7) < 7
    {
        let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
        let bit = ((ly & 7) * 8 + (lx & 7)) as u32;
        let q4 = u64::from(m & 3) | (u64::from(m & 0xC) << 6);
        written[b] |= q4 << bit;
        if non_finite & m != 0 {
            written_z[b] = f32::INFINITY;
            return true;
        }
        let zmax = active_lane_max(z, m);
        if zmax > written_z[b] {
            written_z[b] = zmax;
        }
        return false;
    }
    let zs = z.to_f32s();
    note_block_quad_slow(
        written, written_z, lx, ly, 0, 0, zs[0], zs[1], zs[2], zs[3], non_finite, m,
    )
}

/// Stores four depth lanes at `off` in a tile depth row; callers keep them in bounds.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_depth_chunk(row: &mut [f32; 32], off: usize, v: v128) {
    let off = off.min(TILE_STRIDE - 4);
    let px = Lane4(v).to_f32s();
    let Some(raw) = row.get_mut(off..off + 4) else {
        return;
    };
    let Ok(dst) = <&mut [f32; 4]>::try_from(raw) else {
        return;
    };
    *dst = px;
}

/// Splits two adjacent quads' top and bottom depth pairs into four-float row chunks.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn depth_quad_row_pair(z0: Lane4, z1: Lane4) -> (v128, v128) {
    let top = i8x16_shuffle::<0, 1, 2, 3, 4, 5, 6, 7, 16, 17, 18, 19, 20, 21, 22, 23>(z0.0, z1.0);
    let bot =
        i8x16_shuffle::<8, 9, 10, 11, 12, 13, 14, 15, 24, 25, 26, 27, 28, 29, 30, 31>(z0.0, z1.0);
    (top, bot)
}

/// Updates one full in-tile quad's Hi-Z block and depth bound, matching `note_block_quad`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn hiz_note_quad_fast(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    lx: usize,
    ly: usize,
    z: Lane4,
    non_finite: u32,
) -> bool {
    let b = (((ly >> 3) << 2) | (lx >> 3)) & 15;
    let bit = ((ly & 7) * 8 + (lx & 7)) as u32;
    written[b] |= (0b11u64 << bit) | (0b11u64 << (bit + 8));
    if non_finite != 0 {
        written_z[b] = f32::INFINITY;
        return true;
    }
    let zmax = lane4_max(z);
    if zmax > written_z[b] {
        written_z[b] = zmax;
    }
    false
}

/// True when all 16 quads have full masks and the expected fine or coarse row origins.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn vrs_row_valid(
    pos: &[u64; VRS_QUADS],
    mask: &[u16; VRS_QUADS],
    x0: i32,
    y0: i32,
    coarse: bool,
) -> bool {
    let base = pack_vrs_origin(x0, y0);
    if (base as u32) > u32::MAX - 30 {
        return false;
    }
    let mut bad = 0u64;
    if coarse {
        const OFFSETS: [u64; 4] = [0, 2, 2 << 32, (2 << 32) + 2];
        for s in 0..QUADS_PER_BATCH {
            let q = s * 4;
            let row = base + (4 * s) as u64;
            for lane in 0..4 {
                bad |= pos[q + lane] ^ (row + OFFSETS[lane]);
                bad |= u64::from(mask[q + lane] ^ 0x0F0F);
            }
        }
    } else {
        for q in 0..VRS_QUADS {
            bad |= pos[q] ^ (base + (2 * q) as u64);
            bad |= u64::from(mask[q] ^ 0x0F0F);
        }
    }
    bad == 0
}

/// Cheap row-layout test: `0` general, `1` contiguous fine row, `2` coarse super-quad row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn vrs_opaque_layout_code(batch: &Batch, n: usize) -> usize {
    if n != VRS_QUADS {
        return 0;
    }
    let pos = &batch.vrs_pos;
    let [x0, y0] = unpack_vrs_origin(pos[0]);
    if pos[1] != pack_vrs_origin(x0.wrapping_add(2), y0) {
        return 0;
    }
    let [x2, y2] = unpack_vrs_origin(pos[2]);
    if x2 == x0.wrapping_add(4) && y2 == y0 {
        return 1;
    }
    if x2 == x0 && y2 == y0.wrapping_add(2) {
        return 2;
    }
    0
}

/// Validates and commits a contiguous fine VRS row, one slot at a time.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_opaque_fine(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> Option<bool> {
    if n != VRS_QUADS {
        return None;
    }
    let pos = &batch.vrs_pos;
    let mask = &batch.vrs_mask;
    let [x0, y0] = unpack_vrs_origin(pos[0]);
    let ly = y0.wrapping_sub(tile_y);
    if x0 != tile_x || (ly as u32) >= TILE_SIZE as u32 {
        return None;
    }
    let ly = ly as usize;
    if write_depth && track && (ly & 7) == 7 {
        return None;
    }
    if !vrs_row_valid(pos, mask, x0, y0, false) {
        return None;
    }
    let TileCache { color, depth, .. } = cache;
    let (color_rows, _) = color.as_flattened_mut().as_chunks_mut::<128>();
    let r1 = (ly + 1) & (TILE_SIZE as usize - 1);
    let (crow0, crow1) = split_row_pair(color_rows, ly, r1)?;
    let (depth_rows, _) = depth.as_chunks_mut::<32>();
    let (drow0, drow1) = split_row_pair(depth_rows, ly, r1)?;
    let mut tainted = false;
    for s in 0..QUADS_PER_BATCH {
        let q = s * 4;
        let px = pack_rgba8_slot_v128(
            batch.outs[0][0].0[s],
            batch.outs[0][1].0[s],
            batch.outs[0][2].0[s],
            batch.outs[0][3].0[s],
            alpha_or,
        );
        let top = i32x4_shuffle::<0, 0, 1, 1>(px, px);
        let bot = i32x4_shuffle::<2, 2, 3, 3>(px, px);
        let off = s * 32;
        store_color_chunk(crow0, off, top);
        store_color_chunk(crow1, off, top);
        store_color_chunk(crow0, off + 16, bot);
        store_color_chunk(crow1, off + 16, bot);
        if write_depth {
            let (z0, f0) = sanitize_depth_lane_finite(batch.vrs_depth[q]);
            let (z1, f1) = sanitize_depth_lane_finite(batch.vrs_depth[q + 1]);
            let (z2, f2) = sanitize_depth_lane_finite(batch.vrs_depth[q + 2]);
            let (z3, f3) = sanitize_depth_lane_finite(batch.vrs_depth[q + 3]);
            let all_finite = f0.and(f1).and(f2).and(f3);
            let (top01, bot01) = depth_quad_row_pair(z0, z1);
            let (top23, bot23) = depth_quad_row_pair(z2, z3);
            let doff = s * 8;
            store_depth_chunk(drow0, doff, top01);
            store_depth_chunk(drow0, doff + 4, top23);
            store_depth_chunk(drow1, doff, bot01);
            store_depth_chunk(drow1, doff + 4, bot23);
            if track {
                let b = (((ly >> 3) << 2) | s) & 15;
                hiz_written[b] |= 0xFFFFu64 << ((ly & 7) * 8);
                if !all_finite.mask_all() {
                    hiz_written_z[b] = f32::INFINITY;
                    tainted = true;
                } else {
                    let zmax = lane4_max(z0.max(z1).max(z2).max(z3));
                    if zmax > hiz_written_z[b] {
                        hiz_written_z[b] = zmax;
                    }
                }
            }
        }
    }
    Some(tainted)
}

/// Validates and commits four coarse super-quads in one VRS batch row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_opaque_coarse(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> Option<bool> {
    if n != VRS_QUADS {
        return None;
    }
    let pos = &batch.vrs_pos;
    let mask = &batch.vrs_mask;
    let [x0, y0] = unpack_vrs_origin(pos[0]);
    let lx = x0.wrapping_sub(tile_x);
    let ly = y0.wrapping_sub(tile_y);
    if lx < 0 || lx > TILE_SIZE - 16 || ly < 0 || ly > TILE_SIZE - 4 {
        return None;
    }
    let lx = lx as usize;
    let ly = ly as usize;
    if write_depth && track && ((lx & 1) != 0 || matches!(ly & 7, 5 | 7)) {
        return None;
    }
    if !vrs_row_valid(pos, mask, x0, y0, true) {
        return None;
    }
    let TileCache { color, depth, .. } = cache;
    let (color_rows, _) = color.as_flattened_mut().as_chunks_mut::<128>();
    let Some(crows) = color_rows.get_mut(ly..ly + 4) else {
        return None;
    };
    let [crow0, crow1, crow2, crow3] = crows else {
        return None;
    };
    let (depth_rows, _) = depth.as_chunks_mut::<32>();
    let Some(drows) = depth_rows.get_mut(ly..ly + 4) else {
        return None;
    };
    let [drow0, drow1, drow2, drow3] = drows else {
        return None;
    };
    let mut tainted = false;
    for s in 0..QUADS_PER_BATCH {
        let q = s * 4;
        let px = pack_rgba8_slot_v128(
            batch.outs[0][0].0[s],
            batch.outs[0][1].0[s],
            batch.outs[0][2].0[s],
            batch.outs[0][3].0[s],
            alpha_or,
        );
        let top = i32x4_shuffle::<0, 0, 1, 1>(px, px);
        let bot = i32x4_shuffle::<2, 2, 3, 3>(px, px);
        let off = lx * 4 + s * 16;
        store_color_chunk(crow0, off, top);
        store_color_chunk(crow1, off, top);
        store_color_chunk(crow2, off, bot);
        store_color_chunk(crow3, off, bot);
        if write_depth {
            let (z0, nf0) = sanitize_depth_lane_checked(batch.vrs_depth[q]);
            let (z1, nf1) = sanitize_depth_lane_checked(batch.vrs_depth[q + 1]);
            let (z2, nf2) = sanitize_depth_lane_checked(batch.vrs_depth[q + 2]);
            let (z3, nf3) = sanitize_depth_lane_checked(batch.vrs_depth[q + 3]);
            let (top01, bot01) = depth_quad_row_pair(z0, z1);
            let (top23, bot23) = depth_quad_row_pair(z2, z3);
            let x = lx + s * 4;
            store_depth_chunk(drow0, x, top01);
            store_depth_chunk(drow1, x, bot01);
            store_depth_chunk(drow2, x, top23);
            store_depth_chunk(drow3, x, bot23);
            if track {
                tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x, ly, z0, nf0);
                tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x + 2, ly, z1, nf1);
                tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x, ly + 2, z2, nf2);
                tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x + 2, ly + 2, z3, nf3);
            }
        }
    }
    Some(tainted)
}

/// Runtime-indexed VRS row flush so each layout keeps its own frame and registers.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type VrsOpaqueFlushFn = for<'a, 'b, 'c, 'd> fn(
    &'a mut TileCache,
    &'b Batch,
    i32,
    i32,
    usize,
    bool,
    bool,
    u32,
    &'c mut [u64; 16],
    &'d mut [f32; 16],
) -> Option<bool>;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn vrs_opaque_flush_fine_entry(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> Option<bool> {
    flush_vrs_opaque_fine(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
fn vrs_opaque_flush_coarse_entry(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> Option<bool> {
    flush_vrs_opaque_coarse(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

/// `1` fine row, `2` coarse super-quad row; slot `0` mirrors fine so the table keeps its index.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const VRS_OPAQUE_FLUSH: [VrsOpaqueFlushFn; 3] = [
    vrs_opaque_flush_fine_entry,
    vrs_opaque_flush_fine_entry,
    vrs_opaque_flush_coarse_entry,
];

/// True when every lane of a slot's four channel quads lies in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn slot_lanes_in_unit(sr: Lane4, sg: Lane4, sb: Lane4, sa: Lane4) -> bool {
    let z = Lane4::zero();
    let m = u32x4_max(
        u32x4_max(sr.add(z).0, sg.add(z).0),
        u32x4_max(sb.add(z).0, sa.add(z).0),
    );
    Lane4(u32x4_le(m, i32x4_splat(0x3f80_0000))).mask_all()
}

/// Packs a slot's four in-unit channel quads into four RGBA8 words, one per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn pack_slot_words(r: Lane4, g: Lane4, b: Lane4, a: Lane4) -> v128 {
    v128_or(
        v128_or(pack_u8_lanes_unit(r), i32x4_shl(pack_u8_lanes_unit(g), 8)),
        v128_or(
            i32x4_shl(pack_u8_lanes_unit(b), 16),
            i32x4_shl(pack_u8_lanes_unit(a), 24),
        ),
    )
}

/// True when one packed quad word is a blend no-op for `KIND` at alpha 0.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn fixed_word_transparent<const KIND: u8>(word: u32) -> bool {
    if KIND == FIXED_PREMULT {
        word == 0
    } else {
        word < 0x0100_0000
    }
}

/// Fixed-point VRS quad commit from a pre-packed source word, two pixels per `u16x8`.
/// Rows that do not wrap commit pixel pairs; wrapped or partial quads commit masked pixels.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_fixed_vrs_quad_word<const KIND: u8>(
    cache: &mut TileCache,
    at0: usize,
    at2: usize,
    alpha_or: u32,
    word: u32,
    qm: u32,
) {
    // Alpha-zero sources blend to exactly dst (PREMULT needs all-zero RGB) when not forcing alpha.
    if alpha_or == 0 && fixed_word_transparent::<KIND>(word) {
        return;
    }
    let at0 = at0 & TILE_MASK;
    let at2 = at2 & TILE_MASK;
    // Opaque overwrite families blend to exactly src at alpha 255; additive families keep dst.
    if fixed_overwrites_opaque(KIND) && word >= 0xFF00_0000 {
        let out_word = word | alpha_or;
        if qm == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
            let dup = u64::from(out_word) | (u64::from(out_word) << 32);
            store_pixel_pair(&mut cache.color, at0, dup);
            store_pixel_pair(&mut cache.color, at2, dup);
            return;
        }
        let px = out_word.to_le_bytes();
        let mut bits = qm;
        while bits != 0 {
            let li = (bits.trailing_zeros() as usize) & 3;
            bits &= bits - 1;
            let at = ((if li & 2 == 0 { at0 } else { at2 }) + (li & 1)) & TILE_MASK;
            cache.color[at] = px;
        }
        return;
    }
    let src = u16x8_extend_low_u8x16(u64x2(u64::from(word) | (u64::from(word) << 32), 0));
    if qm == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
        let top = load_pixel_pair(&cache.color, at0);
        let bot = load_pixel_pair(&cache.color, at2);
        let dst = u64x2(top, bot);
        let (out01, out23) = blend_fixed_pair_u16_both::<KIND>(
            src,
            u16x8_extend_low_u8x16(dst),
            u16x8_extend_high_u8x16(dst),
        );
        let bytes = v128_or(
            u8x16_narrow_i16x8(out01, out23),
            i32x4_splat(alpha_or as i32),
        );
        let top_out = i64x2_extract_lane::<0>(bytes) as u64;
        let bot_out = i64x2_extract_lane::<1>(bytes) as u64;
        store_pixel_pair(&mut cache.color, at0, top_out);
        store_pixel_pair(&mut cache.color, at2, bot_out);
        return;
    }
    let at1 = (at0 + 1) & TILE_MASK;
    let at3 = (at2 + 1) & TILE_MASK;
    let dst01 = fixed_dst_pair_at(cache, at0)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at0], cache.color[at1]));
    let dst23 = fixed_dst_pair_at(cache, at2)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at2], cache.color[at3]));
    let (out01, out23) = blend_fixed_pair_u16_both::<KIND>(src, dst01, dst23);
    let (p0, p1) = narrow_fixed_pair(out01);
    let (p2, p3) = narrow_fixed_pair(out23);
    let top_out = u64::from(u32::from_le_bytes(p0) | alpha_or)
        | (u64::from(u32::from_le_bytes(p1) | alpha_or) << 32);
    let bot_out = u64::from(u32::from_le_bytes(p2) | alpha_or)
        | (u64::from(u32::from_le_bytes(p3) | alpha_or) << 32);
    let mut bits = qm;
    while bits != 0 {
        let li = (bits.trailing_zeros() as usize) & 3;
        bits &= bits - 1;
        let pick = 0u64.wrapping_sub(u64::from((li >> 1) as u32));
        let pair = top_out ^ ((top_out ^ bot_out) & pick);
        let word = (pair >> ((li & 1) << 5)) as u32;
        let at = ((if li & 2 == 0 { at0 } else { at2 }) + (li & 1)) & TILE_MASK;
        cache.color[at] = word.to_le_bytes();
    }
}

/// Commits an opaque VRS batch into the tile cache; returns whether Hi-Z was tainted.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn flush_vrs_opaque(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let n = n.min(VRS_QUADS);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let code = vrs_opaque_layout_code(batch, n);
        if code != 0 {
            if let Some(tainted) = VRS_OPAQUE_FLUSH[code](
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                hiz_written,
                hiz_written_z,
            ) {
                return tainted;
            }
        }
        return flush_vrs_opaque_general(
            cache,
            batch,
            tile_x,
            tile_y,
            n,
            write_depth,
            track,
            alpha_or,
            hiz_written,
            hiz_written_z,
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    flush_vrs_opaque_general(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

/// Runtime-indexed general opaque VRS loop: color-only, depth, or depth with Hi-Z.
type VrsOpaqueGeneralFn = for<'a, 'b, 'c, 'd> fn(
    &'a mut TileCache,
    &'b Batch,
    i32,
    i32,
    usize,
    u32,
    &'c mut [u64; 16],
    &'d mut [f32; 16],
) -> bool;

/// General opaque VRS commit for partial, non-contiguous, or boundary batches.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_opaque_general_impl<const WRITE_DEPTH: bool, const TRACK: bool>(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let n = n.min(VRS_QUADS);
    let TileCache { color, depth, .. } = cache;
    let mut tainted = false;
    let mut lo = 0u64;
    let mut hi = 0u64;
    let outs = &batch.outs[0];
    for q in 0..n {
        let q = q & (VRS_QUADS - 1);
        let lane = q & 3;
        if lane == 0 {
            let slot = (q >> 2) & QUAD_MASK;
            let [w0, w1, w2, w3] = pack_rgba8_quad_or_words(
                outs[0].0[slot],
                outs[1].0[slot],
                outs[2].0[slot],
                outs[3].0[slot],
                alpha_or,
            );
            lo = u64::from(w0) | (u64::from(w1) << 32);
            hi = u64::from(w2) | (u64::from(w3) << 32);
        }
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let word = slot_word(lo, hi, lane);
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let lx = px0 - tile_x;
        let ly = py0 - tile_y;
        let at0 = (ly as usize * TILE_STRIDE + lx as usize) & TILE_MASK;
        let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
        let (zl, non_finite) = if WRITE_DEPTH {
            if TRACK {
                sanitize_depth_lane_checked(batch.vrs_depth[q])
            } else {
                (sanitize_depth_lane_plain(batch.vrs_depth[q]), 0)
            }
        } else {
            (Lane4::zero(), 0u32)
        };
        if m == 0xF
            && (lx as u32) < (TILE_SIZE - 1) as u32
            && (ly as u32) < (TILE_SIZE - 1) as u32
            && ((lx | ly) & 1) == 0
        {
            let dup = u64::from(word) | (u64::from(word) << 32);
            let bytes = dup.to_le_bytes();
            let (color_pairs, _) = color.as_flattened_mut().as_chunks_mut::<8>();
            // `at0`/`at2` are masked to `TILE_MASK`; `get_mut` keeps both pair stores panic-free.
            let p0 = (at0 >> 1) & (TILE_PIXELS / 2 - 1);
            let p2 = (at2 >> 1) & (TILE_PIXELS / 2 - 1);
            if let Some(pair) = color_pairs.get_mut(p0) {
                *pair = bytes;
            }
            if let Some(pair) = color_pairs.get_mut(p2) {
                *pair = bytes;
            }
            if WRITE_DEPTH {
                let zs = zl.to_f32s();
                let (depth_pairs, _) = depth.as_chunks_mut::<2>();
                if let Some(pair) = depth_pairs.get_mut(p0) {
                    *pair = [zs[0], zs[1]];
                }
                if let Some(pair) = depth_pairs.get_mut(p2) {
                    *pair = [zs[2], zs[3]];
                }
                if TRACK {
                    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                    {
                        tainted |= hiz_note_quad_fast(
                            hiz_written,
                            hiz_written_z,
                            lx as usize,
                            ly as usize,
                            zl,
                            non_finite,
                        );
                    }
                    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
                    {
                        tainted |= note_block_quad_sanitized(
                            hiz_written,
                            hiz_written_z,
                            lx,
                            ly,
                            zl,
                            non_finite,
                            0xF,
                        );
                    }
                }
            }
            continue;
        }
        let px = word.to_le_bytes();
        if m == 0xF {
            let at1 = (at0 + 1) & TILE_MASK;
            let at3 = (at2 + 1) & TILE_MASK;
            color[at0] = px;
            color[at1] = px;
            color[at2] = px;
            color[at3] = px;
            if WRITE_DEPTH {
                let zs = zl.to_f32s();
                depth[at0] = zs[0];
                depth[at1] = zs[1];
                depth[at2] = zs[2];
                depth[at3] = zs[3];
            }
        } else if WRITE_DEPTH {
            let zs = zl.to_f32s();
            let mut bits = m;
            while bits != 0 {
                let li = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let at = (at0 + ((li & 1) | ((li & 2) << 4))) & TILE_MASK;
                depth[at] = match li {
                    0 => zs[0],
                    1 => zs[1],
                    2 => zs[2],
                    _ => zs[3],
                };
                color[at] = px;
            }
        } else {
            let mut bits = m;
            while bits != 0 {
                let li = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let at = (at0 + ((li & 1) | ((li & 2) << 4))) & TILE_MASK;
                color[at] = px;
            }
        }
        if WRITE_DEPTH && TRACK {
            tainted |=
                note_block_quad_sanitized(hiz_written, hiz_written_z, lx, ly, zl, non_finite, m);
        }
    }
    tainted
}

/// `0` color-only, `1` depth, `2` depth with Hi-Z tracking.
const VRS_OPAQUE_GENERAL: [VrsOpaqueGeneralFn; 3] = [
    flush_vrs_opaque_general_impl::<false, false>,
    flush_vrs_opaque_general_impl::<true, false>,
    flush_vrs_opaque_general_impl::<true, true>,
];

/// General opaque VRS commit for partial, non-contiguous, or boundary batches.
#[allow(clippy::too_many_arguments)]
fn flush_vrs_opaque_general(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let code = match (write_depth, track) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    };
    VRS_OPAQUE_GENERAL[code](
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        alpha_or,
        hiz_written,
        hiz_written_z,
    )
}

/// Reads one lane's four RGBA channels from a slot's fragment outputs.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn lane_channels(batch: &Batch, slot: usize, lane: usize) -> (f32, f32, f32, f32) {
    (
        lane_of(batch.outs[0][0].0[slot], lane),
        lane_of(batch.outs[0][1].0[slot], lane),
        lane_of(batch.outs[0][2].0[slot], lane),
        lane_of(batch.outs[0][3].0[slot], lane),
    )
}

/// Packs one lane's channels into its RGBA8 word when every channel is in `0..=1`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn lane_unit_word(r: f32, g: f32, b: f32, a: f32) -> Option<u32> {
    let src = Lane4::from_f32s(r, g, b, a);
    if channels_in_unit(src) {
        Some(blend_lane_word_unit(src))
    } else {
        None
    }
}

/// Packs one in-unit quad source into its RGBA8 word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_lane_word_unit(src: Lane4) -> u32 {
    let packed = pack_u8_lanes_unit(src);
    let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 0, 0, 0, 0, 0, 0, 0>(packed, packed);
    i32x4_extract_lane::<0>(bytes) as u32
}

/// Validates and commits a full-mask contiguous VRS blend row; `None` falls back to the
/// general per-quad loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_blend_row<const FIXED: u8, const COARSE: bool>(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> Option<bool> {
    if n != VRS_QUADS {
        return None;
    }
    let pos = &batch.vrs_pos;
    let mask = &batch.vrs_mask;
    let [x0, y0] = unpack_vrs_origin(pos[0]);
    let (lx, ly) = if COARSE {
        let lx = x0.wrapping_sub(tile_x);
        let ly = y0.wrapping_sub(tile_y);
        if lx < 0 || lx > TILE_SIZE - 16 || ly < 0 || ly > TILE_SIZE - 4 {
            return None;
        }
        if write_depth && track && ((lx & 1) != 0 || matches!(ly & 7, 5 | 7)) {
            return None;
        }
        (lx as usize, ly as usize)
    } else {
        let ly = y0.wrapping_sub(tile_y);
        if x0 != tile_x || (ly as u32) >= TILE_SIZE as u32 {
            return None;
        }
        let ly = ly as usize;
        if write_depth && track && (ly & 7) == 7 {
            return None;
        }
        (0usize, ly)
    };
    if !vrs_row_valid(pos, mask, x0, y0, COARSE) {
        return None;
    }
    let has_fixed = FIXED != 0xFF;
    let base = ly * TILE_STRIDE + lx;
    let mut tainted = false;
    // Runtime-derived bounds keep the slot and lane loops rolled in the Wasm output.
    let slots = QUADS_PER_BATCH.min(batch.vrs_quads.wrapping_add(QUADS_PER_BATCH));
    let lanes = 4usize.min(batch.vrs_quads.wrapping_add(4));
    if write_depth {
        let TileCache { depth, .. } = cache;
        let (depth_rows, _) = depth.as_chunks_mut::<32>();
        if COARSE {
            let Some(drows) = depth_rows.get_mut(ly..ly + 4) else {
                return None;
            };
            let [drow0, drow1, drow2, drow3] = drows else {
                return None;
            };
            for s in 0..slots {
                let s = s & QUAD_MASK;
                let q = s * 4;
                let (z0, nf0) = sanitize_depth_lane_checked(batch.vrs_depth[q]);
                let (z1, nf1) = sanitize_depth_lane_checked(batch.vrs_depth[q + 1]);
                let (z2, nf2) = sanitize_depth_lane_checked(batch.vrs_depth[q + 2]);
                let (z3, nf3) = sanitize_depth_lane_checked(batch.vrs_depth[q + 3]);
                let (top01, bot01) = depth_quad_row_pair(z0, z1);
                let (top23, bot23) = depth_quad_row_pair(z2, z3);
                let x = lx + s * 4;
                store_depth_chunk(drow0, x, top01);
                store_depth_chunk(drow1, x, bot01);
                store_depth_chunk(drow2, x, top23);
                store_depth_chunk(drow3, x, bot23);
                if track {
                    tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x, ly, z0, nf0);
                    tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x + 2, ly, z1, nf1);
                    tainted |= hiz_note_quad_fast(hiz_written, hiz_written_z, x, ly + 2, z2, nf2);
                    tainted |=
                        hiz_note_quad_fast(hiz_written, hiz_written_z, x + 2, ly + 2, z3, nf3);
                }
            }
        } else {
            let r1 = (ly + 1) & (TILE_SIZE as usize - 1);
            let (drow0, drow1) = split_row_pair(depth_rows, ly, r1)?;
            for s in 0..slots {
                let s = s & QUAD_MASK;
                let q = s * 4;
                let (z0, f0) = sanitize_depth_lane_finite(batch.vrs_depth[q]);
                let (z1, f1) = sanitize_depth_lane_finite(batch.vrs_depth[q + 1]);
                let (z2, f2) = sanitize_depth_lane_finite(batch.vrs_depth[q + 2]);
                let (z3, f3) = sanitize_depth_lane_finite(batch.vrs_depth[q + 3]);
                let (top01, bot01) = depth_quad_row_pair(z0, z1);
                let (top23, bot23) = depth_quad_row_pair(z2, z3);
                let doff = s * 8;
                store_depth_chunk(drow0, doff, top01);
                store_depth_chunk(drow0, doff + 4, top23);
                store_depth_chunk(drow1, doff, bot01);
                store_depth_chunk(drow1, doff + 4, bot23);
                if track {
                    let all_finite = f0.and(f1).and(f2).and(f3);
                    let b = (((ly >> 3) << 2) | s) & 15;
                    hiz_written[b] |= 0xFFFFu64 << ((ly & 7) * 8);
                    if !all_finite.mask_all() {
                        hiz_written_z[b] = f32::INFINITY;
                        tainted = true;
                    } else {
                        let zmax = lane4_max(z0.max(z1).max(z2).max(z3));
                        if zmax > hiz_written_z[b] {
                            hiz_written_z[b] = zmax;
                        }
                    }
                }
            }
        }
    }
    for s in 0..slots {
        let s = s & QUAD_MASK;
        if has_fixed {
            let r4 = batch.outs[0][0].0[s];
            let g4 = batch.outs[0][1].0[s];
            let b4 = batch.outs[0][2].0[s];
            let a4 = batch.outs[0][3].0[s];
            if slot_lanes_in_unit(r4, g4, b4, a4) {
                let words_v = pack_slot_words(r4, g4, b4, a4);
                if alpha_or == 0 && fixed_pixels_transparent::<FIXED>(words_v) {
                    continue;
                }
                let src01 = i32x4_shuffle::<0, 0, 1, 1>(words_v, words_v);
                let src23 = i32x4_shuffle::<2, 2, 3, 3>(words_v, words_v);
                let alpha_or_v = i32x4_splat(alpha_or as i32);
                let overwrite = fixed_pixels_overwrite::<FIXED>(words_v);
                let color = &mut cache.color;
                if COARSE {
                    let top = ly * TILE_STRIDE + lx + s * 4;
                    if overwrite {
                        let o01 = v128_or(src01, alpha_or_v);
                        let o23 = v128_or(src23, alpha_or_v);
                        store_color_pixels(color, top, o01);
                        store_color_pixels(color, top + TILE_STRIDE, o01);
                        store_color_pixels(color, top + 2 * TILE_STRIDE, o23);
                        store_color_pixels(color, top + 3 * TILE_STRIDE, o23);
                    } else {
                        blend_fixed_vrs_chunk_rows::<FIXED>(
                            color,
                            top,
                            top + TILE_STRIDE,
                            src01,
                            alpha_or_v,
                        );
                        blend_fixed_vrs_chunk_rows::<FIXED>(
                            color,
                            top + 2 * TILE_STRIDE,
                            top + 3 * TILE_STRIDE,
                            src23,
                            alpha_or_v,
                        );
                    }
                } else {
                    let r1 = (ly + 1) & (TILE_SIZE as usize - 1);
                    let top = ly * TILE_STRIDE + s * 8;
                    let bot = r1 * TILE_STRIDE + s * 8;
                    if overwrite {
                        let o01 = v128_or(src01, alpha_or_v);
                        let o23 = v128_or(src23, alpha_or_v);
                        store_color_pixels(color, top, o01);
                        store_color_pixels(color, top + 4, o23);
                        store_color_pixels(color, bot, o01);
                        store_color_pixels(color, bot + 4, o23);
                    } else {
                        blend_fixed_vrs_chunk_rows::<FIXED>(color, top, bot, src01, alpha_or_v);
                        blend_fixed_vrs_chunk_rows::<FIXED>(
                            color,
                            top + 4,
                            bot + 4,
                            src23,
                            alpha_or_v,
                        );
                    }
                }
                continue;
            }
        }
        for lane in 0..lanes {
            let (ox, oy) = if COARSE {
                (s * 4 + (lane & 1) * 2, (lane >> 1) * 2)
            } else {
                (s * 8 + lane * 2, 0)
            };
            let at0 = base + ox + oy * TILE_STRIDE;
            let at1 = at0 + 1;
            let at2 = if COARSE {
                at0 + TILE_STRIDE
            } else {
                (at0 + TILE_STRIDE) & TILE_MASK
            };
            let at3 = at2 + 1;
            if has_fixed {
                let (r, g, b, a) = lane_channels(batch, s, lane);
                if let Some(word) = lane_unit_word(r, g, b, a) {
                    blend_fixed_vrs_quad_word::<FIXED>(cache, at0, at2, alpha_or, word, 0xF);
                    continue;
                }
                blend_fast_vrs_quad_float(
                    &mut cache.color,
                    kind,
                    at0,
                    at1,
                    at2,
                    at3,
                    alpha_or,
                    r,
                    g,
                    b,
                    a,
                    0xF,
                );
            } else {
                let (r, g, b, a) = lane_channels(batch, s, lane);
                blend_fast_vrs_quad_float(
                    &mut cache.color,
                    kind,
                    at0,
                    at1,
                    at2,
                    at3,
                    alpha_or,
                    r,
                    g,
                    b,
                    a,
                    0xF,
                );
            }
        }
    }
    Some(tainted)
}

/// Fast-blend VRS commit specialized on one fixed-point family.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_blend_impl<const FIXED: u8>(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let n = n.min(VRS_QUADS);
    let has_fixed = FIXED != 0xFF;
    let code = vrs_opaque_layout_code(batch, n);
    if code != 0 {
        let row = if code == 1 {
            flush_vrs_blend_row::<FIXED, false>(
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            )
        } else {
            flush_vrs_blend_row::<FIXED, true>(
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            )
        };
        if let Some(tainted) = row {
            return tainted;
        }
    }
    let mut tainted = false;
    let mut slot_fixed = false;
    let (mut lo, mut hi) = (0u64, 0u64);
    for q in 0..n {
        let q = q & (VRS_QUADS - 1);
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        if lane == 0 {
            slot_fixed = if has_fixed {
                let r4 = batch.outs[0][0].0[slot];
                let g4 = batch.outs[0][1].0[slot];
                let b4 = batch.outs[0][2].0[slot];
                let a4 = batch.outs[0][3].0[slot];
                if slot_lanes_in_unit(r4, g4, b4, a4) {
                    let words = pack_slot_words(r4, g4, b4, a4);
                    lo = i64x2_extract_lane::<0>(words) as u64;
                    hi = i64x2_extract_lane::<1>(words) as u64;
                    true
                } else {
                    false
                }
            } else {
                false
            };
        }
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
        let at1 = (at0 + 1) & TILE_MASK;
        let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
        let at3 = (at2 + 1) & TILE_MASK;
        if write_depth {
            tainted |= vrs_depth_quad(
                &mut cache.depth,
                batch.vrs_depth[q],
                m,
                at0,
                at1,
                at2,
                at3,
                px0,
                py0,
                tile_x,
                tile_y,
                track,
                hiz_written,
                hiz_written_z,
            );
        }
        if has_fixed {
            let mut use_word = slot_fixed;
            let mut word = 0u32;
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0, 0.0, 0.0);
            if slot_fixed {
                let pick = 0u64.wrapping_sub(u64::from((lane >> 1) as u32));
                let pair = lo ^ ((lo ^ hi) & pick);
                word = (pair >> ((lane & 1) << 5)) as u32;
            } else {
                let (cr, cg, cb, ca) = lane_channels(batch, slot, lane);
                r = cr;
                g = cg;
                b = cb;
                a = ca;
                if let Some(w) = lane_unit_word(r, g, b, a) {
                    word = w;
                    use_word = true;
                }
            }
            if use_word {
                blend_fixed_vrs_quad_word::<FIXED>(cache, at0, at2, alpha_or, word, m);
                continue;
            }
            blend_fast_vrs_quad_float(
                &mut cache.color,
                kind,
                at0,
                at1,
                at2,
                at3,
                alpha_or,
                r,
                g,
                b,
                a,
                m,
            );
        } else {
            let (r, g, b, a) = lane_channels(batch, slot, lane);
            blend_fast_vrs_quad_float(
                &mut cache.color,
                kind,
                at0,
                at1,
                at2,
                at3,
                alpha_or,
                r,
                g,
                b,
                a,
                m,
            );
        }
    }
    tainted
}

/// Runtime-indexed fixed-point VRS blend flush, one specialized loop per family.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
type VrsBlendFixedFn = for<'a, 'b, 'c, 'd> fn(
    &'a mut TileCache,
    &'b Batch,
    i32,
    i32,
    usize,
    bool,
    bool,
    u32,
    BlendFastKind,
    &'c mut [u64; 16],
    &'d mut [f32; 16],
) -> bool;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
macro_rules! vrs_blend_fixed_entry {
    ($name:ident, $kind:expr) => {
        #[allow(clippy::too_many_arguments)]
        fn $name(
            cache: &mut TileCache,
            batch: &Batch,
            tile_x: i32,
            tile_y: i32,
            n: usize,
            write_depth: bool,
            track: bool,
            alpha_or: u32,
            kind: BlendFastKind,
            hiz_written: &mut [u64; 16],
            hiz_written_z: &mut [f32; 16],
        ) -> bool {
            flush_vrs_blend_impl::<$kind>(
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            )
        }
    };
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_0, FIXED_SRC_ALPHA);
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_1, FIXED_SRC_ALPHA_ONE_ALPHA);
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_2, FIXED_PREMULT);
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_3, FIXED_SRC_ALPHA_ONE);
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_4, FIXED_SRC_ALPHA_ONE_ALPHA_ONE);
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
vrs_blend_fixed_entry!(vrs_blend_fixed_5, FIXED_SRC_ALPHA_ONE_KEEP);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const VRS_BLEND_FIXED: [VrsBlendFixedFn; 6] = [
    vrs_blend_fixed_0,
    vrs_blend_fixed_1,
    vrs_blend_fixed_2,
    vrs_blend_fixed_3,
    vrs_blend_fixed_4,
    vrs_blend_fixed_5,
];

/// Non-SIMD or non-fixed fast-blend fallback, one quad centre at a time.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn flush_vrs_blend_general(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    let n = n.min(VRS_QUADS);
    let mut tainted = false;
    let TileCache { color, depth, .. } = cache;
    for q in 0..n {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        let m = vrs_mask_ok(batch.vrs_mask[q]);
        if m == 0 {
            continue;
        }
        let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
        let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
        let at1 = (at0 + 1) & TILE_MASK;
        let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
        let at3 = (at2 + 1) & TILE_MASK;
        if write_depth {
            tainted |= vrs_depth_quad(
                depth,
                batch.vrs_depth[q],
                m,
                at0,
                at1,
                at2,
                at3,
                px0,
                py0,
                tile_x,
                tile_y,
                track,
                hiz_written,
                hiz_written_z,
            );
        }
        let r = lane_of(batch.outs[0][0].0[slot], lane);
        let g = lane_of(batch.outs[0][1].0[slot], lane);
        let b = lane_of(batch.outs[0][2].0[slot], lane);
        let a = lane_of(batch.outs[0][3].0[slot], lane);
        blend_fast_vrs_quad_float(color, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
    }
    tainted
}

/// Commits a fast-blend VRS batch into the tile cache; returns whether Hi-Z was tainted.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn flush_vrs_blend(
    cache: &mut TileCache,
    batch: &Batch,
    tile_x: i32,
    tile_y: i32,
    n: usize,
    write_depth: bool,
    track: bool,
    alpha_or: u32,
    kind: BlendFastKind,
    hiz_written: &mut [u64; 16],
    hiz_written_z: &mut [f32; 16],
) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        if let Some(code) = blend_fixed_code(kind) {
            let idx = (code as usize).min(VRS_BLEND_FIXED.len() - 1);
            return VRS_BLEND_FIXED[idx](
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            );
        }
        return flush_vrs_blend_impl::<0xFF>(
            cache,
            batch,
            tile_x,
            tile_y,
            n,
            write_depth,
            track,
            alpha_or,
            kind,
            hiz_written,
            hiz_written_z,
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    flush_vrs_blend_general(
        cache,
        batch,
        tile_x,
        tile_y,
        n,
        write_depth,
        track,
        alpha_or,
        kind,
        hiz_written,
        hiz_written_z,
    )
}

/// Fixed-point VRS quad commit: the quad's uniform source blends four destination
/// pixels as two `u16x8` pairs.
#[cfg(all(test, target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_fast_vrs_quad_fixed(
    cache: &mut TileCache,
    fixed: BlendFixedKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    src_lane: Lane4,
    qm: u32,
) {
    let packed = pack_u8_lanes_unit(src_lane);
    let src_bytes =
        i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 0, 0, 0, 0, 0, 0, 0>(packed, packed);
    let src = u16x8_extend_low_u8x16(src_bytes);
    let dst01 = fixed_dst_pair_at(cache, at0)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at0], cache.color[at1]));
    let dst23 = fixed_dst_pair_at(cache, at2)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at2], cache.color[at3]));
    let out01 = blend_fixed_pair_u16(fixed, src, dst01);
    let out23 = blend_fixed_pair_u16(fixed, src, dst23);
    let (p0, p1) = narrow_fixed_pair(out01);
    let (p2, p3) = narrow_fixed_pair(out23);
    let w0 = u32::from_le_bytes(p0) | alpha_or;
    let w1 = u32::from_le_bytes(p1) | alpha_or;
    let w2 = u32::from_le_bytes(p2) | alpha_or;
    let w3 = u32::from_le_bytes(p3) | alpha_or;
    if qm == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
        let top = u64::from(w0) | (u64::from(w1) << 32);
        let bot = u64::from(w2) | (u64::from(w3) << 32);
        let color = cache.color.as_flattened_mut();
        let b0 = at0 * 4;
        color[b0..b0 + 8].copy_from_slice(&top.to_le_bytes());
        let b2 = at2 * 4;
        color[b2..b2 + 8].copy_from_slice(&bot.to_le_bytes());
        return;
    }
    let p0 = w0.to_le_bytes();
    let p1 = w1.to_le_bytes();
    let p2 = w2.to_le_bytes();
    let p3 = w3.to_le_bytes();
    if qm & 1 != 0 {
        cache.color[at0] = p0;
    }
    if qm & 2 != 0 {
        cache.color[at1] = p1;
    }
    if qm & 4 != 0 {
        cache.color[at2] = p2;
    }
    if qm & 8 != 0 {
        cache.color[at3] = p3;
    }
}

/// Float fallback for one VRS quad centre, outlined so the dispatcher stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_fast_vrs_quad_float(
    color: &mut [[u8; 4]; TILE_PIXELS],
    kind: BlendFastKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    qm: u32,
) {
    let at0 = at0 & TILE_MASK;
    let at1 = at1 & TILE_MASK;
    let at2 = at2 & TILE_MASK;
    let at3 = at3 & TILE_MASK;
    let (src, mul, factor, mode) = blend_fast_vrs_coeffs(kind, r, g, b, a);
    let blend = |dst: [u8; 4]| -> [u8; 4] {
        let d = div_255(Lane4::from_u8x4(dst));
        let out = match mode {
            1 => src.min(d),
            2 => src.max(d),
            3 => src.mul(mul).add(d.mul(factor)),
            _ => src.mul_add(mul, d.mul(factor)),
        };
        or_packed_px(out.to_u8x4(), alpha_or)
    };
    if qm == 0xF {
        let p0 = blend(color[at0]);
        let p1 = blend(color[at1]);
        let p2 = blend(color[at2]);
        let p3 = blend(color[at3]);
        color[at0] = p0;
        color[at1] = p1;
        color[at2] = p2;
        color[at3] = p3;
        return;
    }
    if qm & 1 != 0 {
        color[at0] = blend(color[at0]);
    }
    if qm & 2 != 0 {
        color[at1] = blend(color[at1]);
    }
    if qm & 4 != 0 {
        color[at2] = blend(color[at2]);
    }
    if qm & 8 != 0 {
        color[at3] = blend(color[at3]);
    }
}

/// Fast-blend commit of one VRS quad centre, outlined so the flush loop keeps no vectors.
#[cfg(test)]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_fast_vrs_quad(
    cache: &mut TileCache,
    kind: BlendFastKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    r: f32,
    g: f32,
    b: f32,
    a: f32,
    qm: u32,
) {
    let at0 = at0 & TILE_MASK;
    let at1 = at1 & TILE_MASK;
    let at2 = at2 & TILE_MASK;
    let at3 = at3 & TILE_MASK;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(fixed) = blend_fixed_kind(kind) {
        let src = Lane4::from_f32s(r, g, b, a);
        if channels_in_unit(src) {
            blend_fast_vrs_quad_fixed(cache, fixed, at0, at1, at2, at3, alpha_or, src, qm);
            return;
        }
    }
    blend_fast_vrs_quad_float(
        &mut cache.color,
        kind,
        at0,
        at1,
        at2,
        at3,
        alpha_or,
        r,
        g,
        b,
        a,
        qm,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::shader::vm::ShaderVm;
    use crate::target::DepthState;

    fn test_batch() -> Box<Batch> {
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        batch
    }

    fn init_cache() -> Box<TileCache> {
        let mut cache = Box::new(TileCache::default());
        for (i, px) in cache.color.iter_mut().enumerate() {
            *px = [
                (i & 0x7F) as u8,
                ((i * 3) & 0x7F) as u8,
                ((i * 5) & 0x7F) as u8,
                0x80,
            ];
        }
        for (i, z) in cache.depth.iter_mut().enumerate() {
            *z = 0.125 + (i & 63) as f32 / 256.0;
        }
        cache
    }

    fn set_quad_color(batch: &mut Batch, q: usize, rgba: [f32; 4]) {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        for (c, &channel) in rgba.iter().enumerate() {
            let mut vals = batch.outs[0][c].0[slot].to_f32s();
            vals[lane] = channel;
            batch.outs[0][c].0[slot] = Lane4::from_f32s(vals[0], vals[1], vals[2], vals[3]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn set_quad(
        batch: &mut Batch,
        q: usize,
        px: i32,
        py: i32,
        cov: u8,
        early: u8,
        z: [f32; 4],
        rgba: [f32; 4],
    ) {
        batch.vrs_pos[q] = pack_vrs_origin(px, py);
        batch.vrs_mask[q] = u16::from(cov) | (u16::from(early) << 8);
        batch.vrs_depth[q] = Lane4::from_f32s(z[0], z[1], z[2], z[3]);
        set_quad_color(batch, q, rgba);
    }

    fn scalar_word(batch: &Batch, slot: usize, lane: usize, alpha_or: u32) -> u32 {
        let r = pack_u8(lane_of(batch.outs[0][0].0[slot], lane));
        let g = pack_u8(lane_of(batch.outs[0][1].0[slot], lane));
        let b = pack_u8(lane_of(batch.outs[0][2].0[slot], lane));
        let a = pack_u8(lane_of(batch.outs[0][3].0[slot], lane));
        u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16) | (u32::from(a) << 24) | alpha_or
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_flush(
        cache: &mut TileCache,
        batch: &Batch,
        tile_x: i32,
        tile_y: i32,
        n: usize,
        write_depth: bool,
        track: bool,
        alpha_or: u32,
        hiz_written: &mut [u64; 16],
        hiz_written_z: &mut [f32; 16],
    ) -> bool {
        let n = n.min(VRS_QUADS);
        let mut tainted = false;
        for q in 0..n {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
            let ats = [
                at0,
                (at0 + 1) & TILE_MASK,
                (at0 + TILE_STRIDE) & TILE_MASK,
                (at0 + TILE_STRIDE + 1) & TILE_MASK,
            ];
            let raw = batch.vrs_depth[q].to_f32s();
            let mut zs = [0.0f32; 4];
            let mut non_finite = 0u32;
            for (i, &v) in raw.iter().enumerate() {
                if v.abs() < f32::INFINITY {
                    zs[i] = v.clamp(0.0, 1.0);
                } else {
                    zs[i] = 1.0;
                    non_finite |= 1 << i;
                }
            }
            let px = scalar_word(batch, slot, lane, alpha_or).to_le_bytes();
            if write_depth {
                for (i, &at) in ats.iter().enumerate() {
                    if m & (1 << i) != 0 {
                        cache.depth[at] = zs[i];
                    }
                }
            }
            for (i, &at) in ats.iter().enumerate() {
                if m & (1 << i) != 0 {
                    cache.color[at] = px;
                }
            }
            if write_depth && track {
                tainted |= note_block_quad(
                    hiz_written,
                    hiz_written_z,
                    px0,
                    py0,
                    tile_x,
                    tile_y,
                    zs[0],
                    zs[1],
                    zs[2],
                    zs[3],
                    non_finite,
                    m,
                );
            }
        }
        tainted
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_same_state(
        got: &TileCache,
        want: &TileCache,
        got_hiz: &[u64; 16],
        want_hiz: &[u64; 16],
        got_z: &[f32; 16],
        want_z: &[f32; 16],
        got_tainted: bool,
        want_tainted: bool,
        label: &str,
    ) {
        assert_eq!(got.color, want.color, "{label}: color");
        assert_eq!(got.depth, want.depth, "{label}: depth");
        assert_eq!(got_hiz, want_hiz, "{label}: hiz bits");
        for i in 0..16 {
            assert_eq!(
                got_z[i].to_bits(),
                want_z[i].to_bits(),
                "{label}: hiz z[{i}]"
            );
        }
        assert_eq!(got_tainted, want_tainted, "{label}: tainted");
    }

    #[test]
    fn general_opaque_matches_reference_for_all_masks_and_alpha() {
        let mut batch = test_batch();
        let positions = [(4, 4), (10, 20), (31, 31), (31, 30), (5, 4), (0, 0)];
        let n = positions.len();
        batch.vrs_quads = n;
        for mask in 1..=0xFu8 {
            for (q, &(px, py)) in positions.iter().enumerate() {
                let (cov, early) = if q & 1 == 0 { (0xF, mask) } else { (mask, 0xF) };
                let base = 0.125 + q as f32 * 0.125;
                let z = [base, base + 0.03125, 0.5, 0.75];
                let rgba = [base, 0.25, 0.5, 0.0];
                set_quad(&mut batch, q, px, py, cov, early, z, rgba);
            }
            for alpha_or in [0u32, 0xFF00_0000] {
                for (write_depth, track) in
                    [(false, false), (false, true), (true, false), (true, true)]
                {
                    let mut got = init_cache();
                    let mut want = init_cache();
                    let mut got_hw = [0x0101_0101_0101_0101u64; 16];
                    let mut want_hw = got_hw;
                    let mut got_hz = core::array::from_fn(|i| 0.05 + i as f32 * 0.01);
                    let mut want_hz = got_hz;
                    let got_tainted = flush_vrs_opaque_general(
                        &mut got,
                        &batch,
                        0,
                        0,
                        n,
                        write_depth,
                        track,
                        alpha_or,
                        &mut got_hw,
                        &mut got_hz,
                    );
                    let want_tainted = reference_flush(
                        &mut want,
                        &batch,
                        0,
                        0,
                        n,
                        write_depth,
                        track,
                        alpha_or,
                        &mut want_hw,
                        &mut want_hz,
                    );
                    let label = format!(
                        "mask={mask:#x} alpha={alpha_or:#x} depth={write_depth} track={track}"
                    );
                    assert_same_state(
                        &got,
                        &want,
                        &got_hw,
                        &want_hw,
                        &got_hz,
                        &want_hz,
                        got_tainted,
                        want_tainted,
                        &label,
                    );
                }
            }
        }
    }

    #[test]
    fn general_opaque_matches_reference_for_small_batches() {
        let mut batch = test_batch();
        for n in [1usize, 2, 3, 4, 5, 7, 8, 12, 16] {
            for q in 0..n {
                let px = 3 + (q as i32 % 5) * 4;
                let py = 5 + (q as i32 / 5) * 4;
                let mask = [0x1u8, 0x3, 0x7, 0xE, 0xF, 0x5, 0xA, 0xC][q & 7];
                let z = [0.25, 0.5, 0.75, 1.0];
                set_quad(&mut batch, q, px, py, 0xF, mask, z, [0.25, 0.5, 0.75, 0.0]);
            }
            batch.vrs_quads = n;
            for (write_depth, track) in [(false, false), (true, false), (true, true)] {
                let mut got = init_cache();
                let mut want = init_cache();
                let mut got_hw = [0u64; 16];
                let mut want_hw = [0u64; 16];
                let mut got_hz = [0.0f32; 16];
                let mut want_hz = [0.0f32; 16];
                let got_tainted = flush_vrs_opaque(
                    &mut got,
                    &batch,
                    0,
                    0,
                    n,
                    write_depth,
                    track,
                    0,
                    &mut got_hw,
                    &mut got_hz,
                );
                let want_tainted = reference_flush(
                    &mut want,
                    &batch,
                    0,
                    0,
                    n,
                    write_depth,
                    track,
                    0,
                    &mut want_hw,
                    &mut want_hz,
                );
                let label = format!("n={n} depth={write_depth} track={track}");
                assert_same_state(
                    &got,
                    &want,
                    &got_hw,
                    &want_hw,
                    &got_hz,
                    &want_hz,
                    got_tainted,
                    want_tainted,
                    &label,
                );
            }
        }
    }

    #[test]
    fn general_opaque_handles_nonfinite_depth_and_tile_offsets() {
        let mut batch = test_batch();
        let tile_x = 3;
        let tile_y = 5;
        let n = 6usize;
        let quads = [
            (tile_x, tile_y, 0xF, 0xF, [0.25; 4]),
            (tile_x + 31, tile_y + 31, 0xF, 0xF, [0.5; 4]),
            (
                tile_x + 8,
                tile_y + 8,
                0xF,
                0xF,
                [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25],
            ),
            (tile_x + 9, tile_y + 8, 0x5, 0xF, [0.75, 0.75, 0.75, 0.75]),
            (tile_x + 8, tile_y + 9, 0xA, 0xF, [-1.0, 2.0, 0.0, 0.5]),
            (tile_x + 16, tile_y + 16, 0xF, 0x7, [0.125; 4]),
        ];
        for (q, &(px, py, cov, early, z)) in quads.iter().enumerate() {
            set_quad(&mut batch, q, px, py, cov, early, z, [0.5, 0.25, 0.75, 0.0]);
        }
        batch.vrs_quads = n;
        let mut got = init_cache();
        let mut want = init_cache();
        let mut got_hw = [0x5555_5555_5555_5555u64; 16];
        let mut want_hw = got_hw;
        let mut got_hz = core::array::from_fn(|i| 0.5 + i as f32 * 0.01);
        let mut want_hz = got_hz;
        let got_tainted = flush_vrs_opaque_general(
            &mut got,
            &batch,
            tile_x,
            tile_y,
            n,
            true,
            true,
            0xFF00_0000,
            &mut got_hw,
            &mut got_hz,
        );
        let want_tainted = reference_flush(
            &mut want,
            &batch,
            tile_x,
            tile_y,
            n,
            true,
            true,
            0xFF00_0000,
            &mut want_hw,
            &mut want_hz,
        );
        assert!(
            got_tainted && want_tainted,
            "non-finite depth must taint Hi-Z"
        );
        assert_same_state(
            &got,
            &want,
            &got_hw,
            &want_hw,
            &got_hz,
            &want_hz,
            got_tainted,
            want_tainted,
            "offsets",
        );
    }

    #[test]
    fn depth_sanitize_fast_paths_match_generic_for_edge_bits() {
        let values = [
            0.0f32,
            -0.0,
            0.125,
            1.0,
            1.5,
            -0.25,
            f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::NAN,
            f32::from_bits(0x7fc0_0001),
            f32::INFINITY,
            f32::NEG_INFINITY,
        ];
        for (i, &a) in values.iter().enumerate() {
            for (j, &b) in values.iter().enumerate() {
                let z = Lane4::from_f32s(
                    a,
                    b,
                    values[(i + 5) % values.len()],
                    values[(j + 7) % values.len()],
                );
                let (checked, non_finite) = sanitize_depth_lane_checked(z);
                let (want, want_non_finite) = sanitize_depth_lane_masked(z);
                assert_eq!(checked.to_bits(), want.to_bits(), "checked bits {i},{j}");
                assert_eq!(non_finite, want_non_finite, "checked mask {i},{j}");
                let plain = sanitize_depth_lane_plain(z);
                let want_plain = sanitize_depth_lane(z);
                assert_eq!(plain.to_bits(), want_plain.to_bits(), "plain bits {i},{j}");
            }
        }
    }

    #[test]
    fn general_opaque_boundary_odd_origins_and_partial_masks_match_reference() {
        let mut batch = test_batch();
        let (tile_x, tile_y) = (9, 11);
        let quads = [
            (tile_x + 5, tile_y + 2, 0xF, 0xF, [0.25, 0.5, 0.75, 1.0]),
            (tile_x + 3, tile_y + 30, 0xF, 0xF, [0.1, 0.2, 0.3, 0.4]),
            (tile_x + 31, tile_y + 31, 0xF, 0xF, [0.4, 0.3, 0.2, 0.1]),
            (tile_x + 31, tile_y + 30, 0xF, 0xF, [0.5, 0.6, 0.7, 0.8]),
            (
                tile_x + 7,
                tile_y + 8,
                0x5,
                0xF,
                [f32::NAN, 0.5, 0.25, 0.75],
            ),
            (
                tile_x + 8,
                tile_y + 9,
                0xF,
                0xA,
                [0.25, f32::INFINITY, f32::NEG_INFINITY, 0.5],
            ),
            (tile_x + 31, tile_y + 30, 0x9, 0xF, [0.9, 0.1, 0.2, 0.3]),
            (
                tile_x + 6,
                tile_y + 6,
                0xF,
                0xF,
                [0.5, f32::NAN, 0.25, f32::INFINITY],
            ),
        ];
        for (q, &(px, py, cov, early, z)) in quads.iter().enumerate() {
            set_quad(&mut batch, q, px, py, cov, early, z, [0.25, 0.5, 0.75, 0.0]);
        }
        batch.vrs_quads = quads.len();
        for alpha_or in [0u32, 0xFF00_0000] {
            for (write_depth, track) in [(false, false), (false, true), (true, false), (true, true)]
            {
                let mut got = init_cache();
                let mut want = init_cache();
                let mut got_hw = [0x5555_5555_5555_5555u64; 16];
                let mut want_hw = got_hw;
                let mut got_hz = core::array::from_fn(|i| 0.25 + i as f32 * 0.02);
                let mut want_hz = got_hz;
                let got_tainted = flush_vrs_opaque_general(
                    &mut got,
                    &batch,
                    tile_x,
                    tile_y,
                    quads.len(),
                    write_depth,
                    track,
                    alpha_or,
                    &mut got_hw,
                    &mut got_hz,
                );
                let want_tainted = reference_flush(
                    &mut want,
                    &batch,
                    tile_x,
                    tile_y,
                    quads.len(),
                    write_depth,
                    track,
                    alpha_or,
                    &mut want_hw,
                    &mut want_hz,
                );
                let label = format!("alpha={alpha_or:#x} depth={write_depth} track={track}");
                assert_eq!(got_tainted, write_depth && track, "{label}: taint");
                assert_same_state(
                    &got,
                    &want,
                    &got_hw,
                    &want_hw,
                    &got_hz,
                    &want_hz,
                    got_tainted,
                    want_tainted,
                    &label,
                );
            }
        }
    }

    #[test]
    fn fine_opaque_row_odd_origin_matches_reference() {
        let mut batch = test_batch();
        let (tile_x, tile_y) = (3, 5);
        let (x0, y0) = (tile_x, tile_y + 30);
        for q in 0..VRS_QUADS {
            let z = if q == 3 {
                [f32::NAN, 0.25, 0.5, 0.75]
            } else if q == 7 {
                [0.2, f32::INFINITY, 0.5, 0.75]
            } else if q == 11 {
                [0.2, 0.3, f32::NEG_INFINITY, 0.75]
            } else {
                let base = 0.05 + q as f32 * 0.05;
                [base, base + 0.01, base + 0.02, base + 0.03]
            };
            let rgba = [q as f32 / 16.0, 0.25, 1.0 - q as f32 / 16.0, 0.5];
            set_quad(&mut batch, q, x0 + 2 * q as i32, y0, 0xF, 0xF, z, rgba);
        }
        batch.vrs_quads = VRS_QUADS;
        for alpha_or in [0u32, 0xFF00_0000] {
            for (write_depth, track) in [(false, false), (false, true), (true, false), (true, true)]
            {
                let mut got = init_cache();
                let mut want = init_cache();
                let mut got_hw = [0x5555_5555_5555_5555u64; 16];
                let mut want_hw = got_hw;
                let mut got_hz = core::array::from_fn(|i| 0.25 + i as f32 * 0.02);
                let mut want_hz = got_hz;
                let got_tainted = flush_vrs_opaque(
                    &mut got,
                    &batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    &mut got_hw,
                    &mut got_hz,
                );
                let want_tainted = reference_flush(
                    &mut want,
                    &batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    &mut want_hw,
                    &mut want_hz,
                );
                let label = format!("alpha={alpha_or:#x} depth={write_depth} track={track}");
                assert_eq!(got_tainted, write_depth && track, "{label}: taint");
                assert_same_state(
                    &got,
                    &want,
                    &got_hw,
                    &want_hw,
                    &got_hz,
                    &want_hz,
                    got_tainted,
                    want_tainted,
                    &label,
                );
            }
        }
    }

    #[test]
    fn general_opaque_overlapping_quads_commit_in_order() {
        let mut batch = test_batch();
        let n = 8usize;
        let quads = [
            (4, 4, 0xF, [0.25; 4], [1.0, 0.0, 0.0, 0.0]),
            (4, 4, 0x5, [0.5; 4], [0.0, 1.0, 0.0, 0.0]),
            (4, 4, 0xA, [0.75; 4], [0.0, 0.0, 1.0, 0.0]),
            (5, 4, 0x1, [1.0; 4], [1.0, 1.0, 0.0, 0.0]),
            (10, 10, 0xF, [0.5; 4], [0.0, 0.0, 0.0, 0.0]),
            (20, 20, 0x2, [0.25; 4], [0.25, 0.25, 0.25, 0.25]),
            (21, 20, 0x8, [0.75; 4], [0.75, 0.75, 0.75, 0.75]),
            (12, 12, 0x6, [0.5; 4], [0.5, 0.5, 0.5, 0.5]),
        ];
        for (q, &(px, py, mask, z, rgba)) in quads.iter().enumerate() {
            set_quad(&mut batch, q, px, py, mask, mask, z, rgba);
        }
        batch.vrs_quads = n;
        for alpha_or in [0u32, 0xFF00_0000] {
            let mut cache = init_cache();
            let mut hw = [0u64; 16];
            let mut hz = [0.0f32; 16];
            let tainted = flush_vrs_opaque_general(
                &mut cache, &batch, 0, 0, n, true, true, alpha_or, &mut hw, &mut hz,
            );
            assert!(!tainted, "finite overlapping quads must not taint Hi-Z");
            let alpha = if alpha_or == 0 { 0 } else { 255 };
            let px = |x: usize, y: usize| cache.color[(y * TILE_STRIDE + x) & TILE_MASK];
            assert_eq!(px(4, 4), [0, 255, 0, alpha]);
            assert_eq!(px(5, 4), [255, 255, 0, alpha]);
            assert_eq!(px(4, 5), [0, 255, 0, alpha]);
            assert_eq!(px(5, 5), [0, 0, 255, alpha]);
            assert_eq!(px(10, 10), [0, 0, 0, alpha]);
            assert_eq!(cache.depth[(4 * TILE_STRIDE + 4) & TILE_MASK], 0.5);
            assert_eq!(cache.depth[(4 * TILE_STRIDE + 5) & TILE_MASK], 1.0);
            assert_eq!(cache.depth[(5 * TILE_STRIDE + 4) & TILE_MASK], 0.5);
            assert_eq!(cache.depth[(5 * TILE_STRIDE + 5) & TILE_MASK], 0.75);
        }
    }

    #[test]
    fn general_opaque_early_mask_leaves_occluded_lanes_untouched() {
        let mut batch = test_batch();
        let (x, y) = (6, 8);
        set_quad(
            &mut batch,
            0,
            x,
            y,
            0xF,
            0x5,
            [0.25, 0.5, 0.75, 1.0],
            [0.25, 0.5, 0.75, 0.0],
        );
        batch.vrs_quads = 1;
        let mut cache = init_cache();
        let before = cache.color;
        let depth_before = cache.depth;
        let mut hw = [0u64; 16];
        let mut hz = [0.0f32; 16];
        flush_vrs_opaque_general(
            &mut cache,
            &batch,
            0,
            0,
            1,
            true,
            true,
            0xFF00_0000,
            &mut hw,
            &mut hz,
        );
        let idx =
            |dx: usize, dy: usize| ((y as usize + dy) * TILE_STRIDE + x as usize + dx) & TILE_MASK;
        assert_eq!(cache.color[idx(0, 0)], [64, 128, 191, 255]);
        assert_eq!(cache.color[idx(0, 1)], [64, 128, 191, 255]);
        assert_eq!(cache.color[idx(1, 0)], before[idx(1, 0)]);
        assert_eq!(cache.color[idx(1, 1)], before[idx(1, 1)]);
        assert_eq!(cache.depth[idx(0, 0)], 0.25);
        assert_eq!(cache.depth[idx(0, 1)], 0.75);
        assert_eq!(cache.depth[idx(1, 0)], depth_before[idx(1, 0)]);
        assert_eq!(cache.depth[idx(1, 1)], depth_before[idx(1, 1)]);
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_blend_flush(
        cache: &mut TileCache,
        batch: &Batch,
        tile_x: i32,
        tile_y: i32,
        n: usize,
        write_depth: bool,
        track: bool,
        alpha_or: u32,
        kind: BlendFastKind,
        hiz_written: &mut [u64; 16],
        hiz_written_z: &mut [f32; 16],
    ) -> bool {
        let n = n.min(VRS_QUADS);
        let mut tainted = false;
        for q in 0..n {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
            let at1 = (at0 + 1) & TILE_MASK;
            let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
            let at3 = (at2 + 1) & TILE_MASK;
            if write_depth {
                let (zl, non_finite) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
                let zs = zl.to_f32s();
                let ats = [at0, at1, at2, at3];
                for (i, &at) in ats.iter().enumerate() {
                    if m & (1 << i) != 0 {
                        cache.depth[at] = zs[i];
                    }
                }
                if track {
                    tainted |= note_block_quad(
                        hiz_written,
                        hiz_written_z,
                        px0,
                        py0,
                        tile_x,
                        tile_y,
                        zs[0],
                        zs[1],
                        zs[2],
                        zs[3],
                        non_finite,
                        m,
                    );
                }
            }
            let r = lane_of(batch.outs[0][0].0[slot], lane);
            let g = lane_of(batch.outs[0][1].0[slot], lane);
            let b = lane_of(batch.outs[0][2].0[slot], lane);
            let a = lane_of(batch.outs[0][3].0[slot], lane);
            blend_fast_vrs_quad_float(
                &mut cache.color,
                kind,
                at0,
                at1,
                at2,
                at3,
                alpha_or,
                r,
                g,
                b,
                a,
                m,
            );
        }
        tainted
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[allow(clippy::too_many_arguments)]
    fn reference_fixed_blend_flush(
        cache: &mut TileCache,
        batch: &Batch,
        tile_x: i32,
        tile_y: i32,
        n: usize,
        write_depth: bool,
        track: bool,
        alpha_or: u32,
        kind: BlendFastKind,
        hiz_written: &mut [u64; 16],
        hiz_written_z: &mut [f32; 16],
    ) -> bool {
        let fixed = blend_fixed_kind(kind).expect("fixed kind");
        let n = n.min(VRS_QUADS);
        let mut tainted = false;
        for q in 0..n {
            let slot = (q >> 2) & QUAD_MASK;
            let lane = q & 3;
            let m = vrs_mask_ok(batch.vrs_mask[q]);
            if m == 0 {
                continue;
            }
            let [px0, py0] = unpack_vrs_origin(batch.vrs_pos[q]);
            let at0 = ((py0 - tile_y) as usize * TILE_STRIDE + (px0 - tile_x) as usize) & TILE_MASK;
            let at1 = (at0 + 1) & TILE_MASK;
            let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
            let at3 = (at2 + 1) & TILE_MASK;
            if write_depth {
                let (zl, non_finite) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
                let zs = zl.to_f32s();
                let ats = [at0, at1, at2, at3];
                for (i, &at) in ats.iter().enumerate() {
                    if m & (1 << i) != 0 {
                        cache.depth[at] = zs[i];
                    }
                }
                if track {
                    tainted |= note_block_quad(
                        hiz_written,
                        hiz_written_z,
                        px0,
                        py0,
                        tile_x,
                        tile_y,
                        zs[0],
                        zs[1],
                        zs[2],
                        zs[3],
                        non_finite,
                        m,
                    );
                }
            }
            let src = [
                pack_u8(lane_of(batch.outs[0][0].0[slot], lane)),
                pack_u8(lane_of(batch.outs[0][1].0[slot], lane)),
                pack_u8(lane_of(batch.outs[0][2].0[slot], lane)),
                pack_u8(lane_of(batch.outs[0][3].0[slot], lane)),
            ];
            let ats = [at0, at1, at2, at3];
            for (i, &at) in ats.iter().enumerate() {
                if m & (1 << i) != 0 {
                    let out = blend_fixed_pixel(fixed, src, cache.color[at]);
                    cache.color[at] = (u32::from_le_bytes(out) | alpha_or).to_le_bytes();
                }
            }
        }
        tainted
    }

    fn blend_commit_batch(multi_tri: bool) -> Box<Batch> {
        let mut batch = test_batch();
        let quads = [
            (4, 4, 0xF, 0xF, [0.25, 0.5, 0.75, 1.0], [0.8, 0.2, 0.1, 0.5]),
            (4, 4, 0x5, 0x5, [0.5, 0.25, 0.75, 0.0], [0.2, 0.7, 0.4, 0.6]),
            (
                4,
                4,
                0xA,
                0xA,
                [0.75, 0.5, 0.25, 0.5],
                [0.1, 0.3, 0.9, 0.25],
            ),
            (
                31,
                30,
                0xF,
                0xF,
                [0.3, 0.3, 0.3, 0.3],
                [0.1, 0.9, 0.5, 0.25],
            ),
            (31, 31, 0xF, 0xF, [0.6, 0.6, 0.6, 0.6], [0.6, 0.2, 0.8, 0.4]),
            (10, 6, 0xC, 0x3, [0.4, 0.4, 0.4, 0.4], [0.5, 0.5, 0.5, 0.5]),
            (8, 8, 0xF, 0x7, [0.7, 0.2, 0.4, 0.9], [0.4, 0.3, 0.2, 0.1]),
            (12, 8, 0x3, 0xF, [0.9, 0.4, 0.2, 0.1], [0.3, 0.9, 0.7, 0.3]),
        ];
        for (q, &(px, py, cov, early, z, rgba)) in quads.iter().enumerate() {
            set_quad(&mut batch, q, px, py, cov, early, z, rgba);
        }
        batch.vrs_quads = quads.len();
        batch.multi_tri = multi_tri;
        batch
    }

    #[test]
    fn opaque_single_and_multi_tri_commit_parity_with_hiz_bounds() {
        for multi_tri in [false, true] {
            let batch = blend_commit_batch(multi_tri);
            for alpha_or in [0u32, 0xFF00_0000] {
                let start_hw = [0x0101_0101_0101_0101u64; 16];
                let start_hz = core::array::from_fn(|i| {
                    if i & 1 == 0 {
                        0.95
                    } else {
                        0.01 + i as f32 * 0.001
                    }
                });
                for (write_depth, track) in [(false, false), (true, false), (true, true)] {
                    let mut got = init_cache();
                    let mut want = init_cache();
                    let mut got_hw = start_hw;
                    let mut want_hw = start_hw;
                    let mut got_hz = start_hz;
                    let mut want_hz = start_hz;
                    let got_tainted = flush_vrs_opaque_general(
                        &mut got,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        &mut got_hw,
                        &mut got_hz,
                    );
                    let want_tainted = reference_flush(
                        &mut want,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        &mut want_hw,
                        &mut want_hz,
                    );
                    let label = format!(
                        "multi_tri={multi_tri} alpha={alpha_or:#x} depth={write_depth} track={track}"
                    );
                    assert_same_state(
                        &got,
                        &want,
                        &got_hw,
                        &want_hw,
                        &got_hz,
                        &want_hz,
                        got_tainted,
                        want_tainted,
                        &label,
                    );
                    for i in 0..16 {
                        assert!(
                            got_hz[i] >= start_hz[i],
                            "{label}: Hi-Z bound lowered at block {i}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn opaque_multi_tri_nonfinite_depth_taints_and_dispatch_matches_general() {
        let mut batch = test_batch();
        let n = 4usize;
        let quads = [
            (
                4,
                4,
                0xF,
                0x3,
                [f32::NAN, 0.5, 0.25, 0.75],
                [0.5, 0.25, 0.75, 0.0],
            ),
            (
                4,
                4,
                0x5,
                0x5,
                [0.25, 0.5, 0.75, 1.0],
                [0.25, 0.5, 0.75, 0.0],
            ),
            (31, 31, 0xF, 0xF, [0.2, 0.4, 0.6, 0.8], [0.1, 0.2, 0.3, 0.4]),
            (8, 8, 0x7, 0xF, [0.3, 0.3, 0.3, 0.3], [0.6, 0.5, 0.4, 0.3]),
        ];
        for (q, &(px, py, cov, early, z, rgba)) in quads.iter().enumerate() {
            set_quad(&mut batch, q, px, py, cov, early, z, rgba);
        }
        batch.vrs_quads = n;
        batch.multi_tri = true;
        for alpha_or in [0u32, 0xFF00_0000] {
            let mut dispatch_cache = init_cache();
            let mut general_cache = init_cache();
            let mut want_cache = init_cache();
            let mut d_hw = [0u64; 16];
            let mut g_hw = [0u64; 16];
            let mut w_hw = [0u64; 16];
            let mut d_hz = [0.0f32; 16];
            let mut g_hz = [0.0f32; 16];
            let mut w_hz = [0.0f32; 16];
            let d_tainted = flush_vrs_opaque(
                &mut dispatch_cache,
                &batch,
                0,
                0,
                n,
                true,
                true,
                alpha_or,
                &mut d_hw,
                &mut d_hz,
            );
            let g_tainted = flush_vrs_opaque_general(
                &mut general_cache,
                &batch,
                0,
                0,
                n,
                true,
                true,
                alpha_or,
                &mut g_hw,
                &mut g_hz,
            );
            let w_tainted = reference_flush(
                &mut want_cache,
                &batch,
                0,
                0,
                n,
                true,
                true,
                alpha_or,
                &mut w_hw,
                &mut w_hz,
            );
            assert!(d_tainted && g_tainted && w_tainted);
            assert_eq!(dispatch_cache.color, general_cache.color);
            assert_eq!(dispatch_cache.depth, general_cache.depth);
            assert_eq!(d_hw, g_hw);
            assert_eq!(d_hz, g_hz);
            assert_same_state(
                &dispatch_cache,
                &want_cache,
                &d_hw,
                &w_hw,
                &d_hz,
                &w_hz,
                d_tainted,
                w_tainted,
                "multi_tri nonfinite",
            );
        }
    }

    #[test]
    fn blend_single_and_multi_tri_commit_parity_with_hiz_bounds() {
        for multi_tri in [false, true] {
            let batch = blend_commit_batch(multi_tri);
            for alpha_or in [0u32, 0xFF00_0000] {
                let start_hw = [0x5555_5555_5555_5555u64; 16];
                let start_hz = core::array::from_fn(|i| {
                    if i & 1 == 0 {
                        0.9
                    } else {
                        0.02 + i as f32 * 0.002
                    }
                });
                for (write_depth, track) in [(false, false), (true, false), (true, true)] {
                    let mut got = init_cache();
                    let mut want = init_cache();
                    let mut got_hw = start_hw;
                    let mut want_hw = start_hw;
                    let mut got_hz = start_hz;
                    let mut want_hz = start_hz;
                    let got_tainted = flush_vrs_blend(
                        &mut got,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        BlendFastKind::OneOne,
                        &mut got_hw,
                        &mut got_hz,
                    );
                    let want_tainted = reference_blend_flush(
                        &mut want,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        BlendFastKind::OneOne,
                        &mut want_hw,
                        &mut want_hz,
                    );
                    let label = format!(
                        "multi_tri={multi_tri} alpha={alpha_or:#x} depth={write_depth} track={track}"
                    );
                    assert_same_state(
                        &got,
                        &want,
                        &got_hw,
                        &want_hw,
                        &got_hz,
                        &want_hz,
                        got_tainted,
                        want_tainted,
                        &label,
                    );
                    for i in 0..16 {
                        assert!(
                            got_hz[i] >= start_hz[i],
                            "{label}: Hi-Z bound lowered at block {i}"
                        );
                    }
                }
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn blend_fixed_vrs_quad_word_matches_scalar_for_all_masks_and_edges() {
        fn check<const KIND: u8>(fixed: BlendFixedKind) {
            let words = [
                [0x40u8, 0x80, 0xC0, 0x40],
                [0x12, 0x34, 0x56, 0xFF],
                [0xFF, 0xFF, 0xFF, 0xFF],
                [0x12, 0x34, 0x56, 0x00],
                [0xFF, 0xFF, 0xFF, 0x00],
                [0x00, 0x00, 0x00, 0x00],
            ];
            let positions = [
                (4usize, 4usize),
                (0, 0),
                (30, 30),
                (31, 30),
                (30, 31),
                (31, 31),
            ];
            for src in words {
                let word = u32::from_le_bytes(src);
                for &(px, py) in &positions {
                    let at0 = (py * TILE_STRIDE + px) & TILE_MASK;
                    let at2 = (at0 + TILE_STRIDE) & TILE_MASK;
                    let ats = [at0, (at0 + 1) & TILE_MASK, at2, (at2 + 1) & TILE_MASK];
                    for qm in 0..=0xFu32 {
                        for alpha_or in [0u32, 0xFF00_0000] {
                            let mut got = init_cache();
                            let before = got.color;
                            let depth_before = got.depth;
                            blend_fixed_vrs_quad_word::<KIND>(
                                &mut got, at0, at2, alpha_or, word, qm,
                            );
                            let mut expected = before;
                            for (i, &at) in ats.iter().enumerate() {
                                if qm & (1 << i) != 0 {
                                    let out = blend_fixed_pixel(fixed, src, before[at]);
                                    expected[at] =
                                        (u32::from_le_bytes(out) | alpha_or).to_le_bytes();
                                }
                            }
                            let label = format!(
                                "kind={KIND} word={word:#010x} pos=({px},{py}) mask={qm:#x} \
                                 alpha={alpha_or:#x}"
                            );
                            assert_eq!(got.color, expected, "{label}: color");
                            assert_eq!(got.depth, depth_before, "{label}: depth");
                        }
                    }
                }
            }
        }
        check::<FIXED_SRC_ALPHA>(BlendFixedKind::SrcAlpha { alpha_one: false });
        check::<FIXED_SRC_ALPHA_ONE_ALPHA>(BlendFixedKind::SrcAlpha { alpha_one: true });
        check::<FIXED_PREMULT>(BlendFixedKind::Premult);
        check::<FIXED_SRC_ALPHA_ONE>(BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        });
        check::<FIXED_SRC_ALPHA_ONE_ALPHA_ONE>(BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        });
        check::<FIXED_SRC_ALPHA_ONE_KEEP>(BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        });
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn blend_fixed_commit_matches_scalar_for_fixed_kinds_and_hiz() {
        let kinds = [
            BlendFastKind::SrcAlpha { alpha_one: false },
            BlendFastKind::SrcAlpha { alpha_one: true },
            BlendFastKind::Premult,
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::SrcAlpha,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::One,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::Keep,
            },
        ];
        let batch = blend_commit_batch(true);
        for kind in kinds {
            for alpha_or in [0u32, 0xFF00_0000] {
                let start_hz = core::array::from_fn(|i| 0.9 - i as f32 * 0.01);
                for (write_depth, track) in [(false, false), (true, false), (true, true)] {
                    let mut got = init_cache();
                    let mut want = init_cache();
                    let mut got_hw = [0u64; 16];
                    let mut want_hw = [0u64; 16];
                    let mut got_hz = start_hz;
                    let mut want_hz = start_hz;
                    let got_tainted = flush_vrs_blend(
                        &mut got,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        kind,
                        &mut got_hw,
                        &mut got_hz,
                    );
                    let want_tainted = reference_fixed_blend_flush(
                        &mut want,
                        &batch,
                        0,
                        0,
                        batch.vrs_quads,
                        write_depth,
                        track,
                        alpha_or,
                        kind,
                        &mut want_hw,
                        &mut want_hz,
                    );
                    let label = format!(
                        "kind={kind:?} alpha={alpha_or:#x} depth={write_depth} track={track}"
                    );
                    assert_same_state(
                        &got,
                        &want,
                        &got_hw,
                        &want_hw,
                        &got_hz,
                        &want_hz,
                        got_tainted,
                        want_tainted,
                        &label,
                    );
                }
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn blend_fixed_general_skips_transparent_slots_like_reference() {
        let n = 8usize;
        let kinds = [
            BlendFastKind::SrcAlpha { alpha_one: false },
            BlendFastKind::SrcAlpha { alpha_one: true },
            BlendFastKind::Premult,
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::SrcAlpha,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::One,
            },
            BlendFastKind::SrcAlphaOne {
                alpha: SrcAlphaOneAlpha::Keep,
            },
        ];
        for zero_rgb in [false, true] {
            let mut batch = test_batch();
            for q in 0..n {
                let px = 4 + (q as i32 % 4) * 5;
                let py = 4 + (q as i32 / 4) * 12;
                let rgba = if q < 4 {
                    if zero_rgb {
                        [0.0, 0.0, 0.0, 0.0]
                    } else {
                        [q as f32 * 0.2, 0.3, 0.4, 0.0]
                    }
                } else if q & 1 == 0 {
                    [0.5, 0.25, 0.75, 0.4]
                } else {
                    [0.5, 0.25, 0.75, 1.0]
                };
                set_quad(&mut batch, q, px, py, 0xF, 0xF, [0.5; 4], rgba);
            }
            batch.vrs_quads = n;
            assert_eq!(vrs_opaque_layout_code(&batch, n), 0);
            for kind in kinds {
                for alpha_or in [0u32, 0xFF00_0000] {
                    for (write_depth, track) in [(false, false), (true, false), (true, true)] {
                        let mut got = init_cache();
                        let mut want = init_cache();
                        let mut got_hw = [0x5555_5555_5555_5555u64; 16];
                        let mut want_hw = got_hw;
                        let mut got_hz = core::array::from_fn(|i| 0.5 + i as f32 * 0.01);
                        let mut want_hz = got_hz;
                        let got_tainted = flush_vrs_blend(
                            &mut got,
                            &batch,
                            0,
                            0,
                            n,
                            write_depth,
                            track,
                            alpha_or,
                            kind,
                            &mut got_hw,
                            &mut got_hz,
                        );
                        let want_tainted = reference_fixed_blend_flush(
                            &mut want,
                            &batch,
                            0,
                            0,
                            n,
                            write_depth,
                            track,
                            alpha_or,
                            kind,
                            &mut want_hw,
                            &mut want_hz,
                        );
                        let label = format!(
                            "zero_rgb={zero_rgb} kind={kind:?} alpha={alpha_or:#x} \
                             depth={write_depth} track={track}"
                        );
                        assert_same_state(
                            &got,
                            &want,
                            &got_hw,
                            &want_hw,
                            &got_hz,
                            &want_hz,
                            got_tainted,
                            want_tainted,
                            &label,
                        );
                    }
                }
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn blend_row_batch(
        tile_x: i32,
        tile_y: i32,
        lx: i32,
        ly: i32,
        coarse: bool,
        vary_channels: bool,
    ) -> Box<Batch> {
        let mut batch = test_batch();
        let x0 = tile_x + lx;
        let y0 = tile_y + ly;
        for q in 0..VRS_QUADS {
            let slot = q >> 2;
            let lane = q & 3;
            let (qx, qy) = if coarse {
                let qx = x0 + (slot * 4 + (lane & 1) * 2) as i32;
                let qy = y0 + ((lane >> 1) * 2) as i32;
                (qx, qy)
            } else {
                (x0 + (q * 2) as i32, y0)
            };
            let base = 0.05 + q as f32 * 0.04;
            let z = match q {
                3 => [f32::NAN, 0.25, 0.5, 0.75],
                7 => [0.2, f32::INFINITY, 0.5, 0.75],
                11 => [0.2, 0.3, f32::NEG_INFINITY, 0.75],
                14 => [-1.0, 2.0, 0.0, 0.5],
                _ => [base, base + 0.01, base + 0.02, base + 0.03],
            };
            let rgba = match q {
                1 => [0.0, 0.0, 0.0, 0.0],
                2 => [1.0, 1.0, 1.0, 1.0],
                5 if vary_channels => [1.5, 0.25, 0.5, 0.75],
                9 if vary_channels => [-0.25, 0.5, 0.75, 0.25],
                _ => [q as f32 / 16.0, 0.25, 1.0 - q as f32 / 16.0, 0.5],
            };
            set_quad(&mut batch, q, qx, qy, 0xF, 0xF, z, rgba);
        }
        batch.vrs_quads = VRS_QUADS;
        batch
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn swap_quads(batch: &mut Batch, qa: usize, qb: usize) {
        let pos = batch.vrs_pos[qa];
        batch.vrs_pos[qa] = batch.vrs_pos[qb];
        batch.vrs_pos[qb] = pos;
        let mask = batch.vrs_mask[qa];
        batch.vrs_mask[qa] = batch.vrs_mask[qb];
        batch.vrs_mask[qb] = mask;
        let depth = batch.vrs_depth[qa];
        batch.vrs_depth[qa] = batch.vrs_depth[qb];
        batch.vrs_depth[qb] = depth;
        let sa = (qa >> 2) & QUAD_MASK;
        let la = qa & 3;
        let sb = (qb >> 2) & QUAD_MASK;
        let lb = qb & 3;
        if sa == sb {
            for channel in &mut batch.outs[0] {
                let mut v = channel.0[sa].to_f32s();
                let tmp = v[la];
                v[la] = v[lb];
                v[lb] = tmp;
                channel.0[sa] = Lane4::from_f32s(v[0], v[1], v[2], v[3]);
            }
            return;
        }
        for channel in &mut batch.outs[0] {
            let mut va = channel.0[sa].to_f32s();
            let mut vb = channel.0[sb].to_f32s();
            let tmp = va[la];
            va[la] = vb[lb];
            vb[lb] = tmp;
            channel.0[sa] = Lane4::from_f32s(va[0], va[1], va[2], va[3]);
            channel.0[sb] = Lane4::from_f32s(vb[0], vb[1], vb[2], vb[3]);
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[allow(clippy::too_many_arguments)]
    fn blend_row_reference<const FIXED: u8>(
        cache: &mut TileCache,
        batch: &Batch,
        tile_x: i32,
        tile_y: i32,
        n: usize,
        write_depth: bool,
        track: bool,
        alpha_or: u32,
        kind: BlendFastKind,
        hiz_written: &mut [u64; 16],
        hiz_written_z: &mut [f32; 16],
    ) -> bool {
        if FIXED == 0xFF {
            reference_blend_flush(
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            )
        } else {
            reference_fixed_blend_flush(
                cache,
                batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            )
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[allow(clippy::too_many_arguments)]
    fn check_blend_row_fast<const FIXED: u8, const COARSE: bool>(
        kind: BlendFastKind,
        tile_x: i32,
        tile_y: i32,
        lx: i32,
        ly: i32,
        vary_channels: bool,
    ) {
        let fast_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, vary_channels);
        let mut general_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, vary_channels);
        swap_quads(&mut general_batch, 1, 2);
        let layout = if COARSE { 2 } else { 1 };
        assert_eq!(
            vrs_opaque_layout_code(&fast_batch, VRS_QUADS),
            layout,
            "fast batch layout"
        );
        assert_eq!(
            vrs_opaque_layout_code(&general_batch, VRS_QUADS),
            0,
            "general batch layout"
        );
        let start_hw = [0x0101_0101_0101_0101u64; 16];
        let start_hz = core::array::from_fn(|i| 0.15 + i as f32 * 0.01);
        for alpha_or in [0u32, 0xFF00_0000] {
            for (write_depth, track) in [(false, false), (false, true), (true, false), (true, true)]
            {
                let label = format!(
                    "FIXED={FIXED} COARSE={COARSE} kind={kind:?} lx={lx} ly={ly} \
                     vary={vary_channels} alpha={alpha_or:#x} depth={write_depth} track={track}"
                );
                let mut fast_cache = init_cache();
                let mut fast_hw = start_hw;
                let mut fast_hz = start_hz;
                let fast_row = flush_vrs_blend_row::<FIXED, COARSE>(
                    &mut fast_cache,
                    &fast_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut fast_hw,
                    &mut fast_hz,
                );
                let fast_tainted = fast_row.unwrap_or_else(|| panic!("{label}: fast declined"));
                let mut general_cache = init_cache();
                let mut general_hw = start_hw;
                let mut general_hz = start_hz;
                let general_tainted = flush_vrs_blend(
                    &mut general_cache,
                    &general_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut general_hw,
                    &mut general_hz,
                );
                assert_same_state(
                    &fast_cache,
                    &general_cache,
                    &fast_hw,
                    &general_hw,
                    &fast_hz,
                    &general_hz,
                    fast_tainted,
                    general_tainted,
                    &label,
                );
                if !vary_channels || FIXED == 0xFF {
                    let mut ref_cache = init_cache();
                    let mut ref_hw = start_hw;
                    let mut ref_hz = start_hz;
                    let ref_tainted = blend_row_reference::<FIXED>(
                        &mut ref_cache,
                        &fast_batch,
                        tile_x,
                        tile_y,
                        VRS_QUADS,
                        write_depth,
                        track,
                        alpha_or,
                        kind,
                        &mut ref_hw,
                        &mut ref_hz,
                    );
                    assert_same_state(
                        &fast_cache,
                        &ref_cache,
                        &fast_hw,
                        &ref_hw,
                        &fast_hz,
                        &ref_hz,
                        fast_tainted,
                        ref_tainted,
                        &format!("{label} reference"),
                    );
                }
                let mut dispatch_cache = init_cache();
                let mut dispatch_hw = start_hw;
                let mut dispatch_hz = start_hz;
                let dispatch_tainted = flush_vrs_blend(
                    &mut dispatch_cache,
                    &fast_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut dispatch_hw,
                    &mut dispatch_hz,
                );
                assert_same_state(
                    &dispatch_cache,
                    &general_cache,
                    &dispatch_hw,
                    &general_hw,
                    &dispatch_hz,
                    &general_hz,
                    dispatch_tainted,
                    general_tainted,
                    &format!("{label} dispatch"),
                );
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[allow(clippy::too_many_arguments)]
    fn check_blend_row_negative<const FIXED: u8, const COARSE: bool>(
        kind: BlendFastKind,
        tile_x: i32,
        tile_y: i32,
        lx: i32,
        ly: i32,
    ) {
        let layout = if COARSE { 2 } else { 1 };
        let start_hw = [0x0505_0505_0505_0505u64; 16];
        let start_hz = core::array::from_fn(|i| 0.2 + i as f32 * 0.005);
        let fast_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, true);
        let mut swapped_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, true);
        swap_quads(&mut swapped_batch, 1, 2);
        assert_eq!(
            vrs_opaque_layout_code(&swapped_batch, VRS_QUADS),
            0,
            "swapped layout"
        );
        let mut probe_cache = init_cache();
        let mut probe_hw = start_hw;
        let mut probe_hz = start_hz;
        let swapped_probe = flush_vrs_blend_row::<FIXED, COARSE>(
            &mut probe_cache,
            &swapped_batch,
            tile_x,
            tile_y,
            VRS_QUADS,
            true,
            true,
            0,
            kind,
            &mut probe_hw,
            &mut probe_hz,
        );
        assert!(
            swapped_probe.is_none(),
            "FIXED={FIXED} COARSE={COARSE}: swapped batch must fall back"
        );
        for (write_depth, track) in [(false, false), (true, true)] {
            let mut fast_cache = init_cache();
            let mut fast_hw = start_hw;
            let mut fast_hz = start_hz;
            let fast_tainted = flush_vrs_blend(
                &mut fast_cache,
                &fast_batch,
                tile_x,
                tile_y,
                VRS_QUADS,
                write_depth,
                track,
                0,
                kind,
                &mut fast_hw,
                &mut fast_hz,
            );
            let mut general_cache = init_cache();
            let mut general_hw = start_hw;
            let mut general_hz = start_hz;
            let general_tainted = flush_vrs_blend(
                &mut general_cache,
                &swapped_batch,
                tile_x,
                tile_y,
                VRS_QUADS,
                write_depth,
                track,
                0,
                kind,
                &mut general_hw,
                &mut general_hz,
            );
            let label =
                format!("FIXED={FIXED} COARSE={COARSE} swapped depth={write_depth} track={track}");
            assert_same_state(
                &fast_cache,
                &general_cache,
                &fast_hw,
                &general_hw,
                &fast_hz,
                &general_hz,
                fast_tainted,
                general_tainted,
                &label,
            );
        }
        let mut partial_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, false);
        partial_batch.vrs_mask[6] = 0x0F05;
        assert_eq!(
            vrs_opaque_layout_code(&partial_batch, VRS_QUADS),
            layout,
            "partial mask layout"
        );
        for alpha_or in [0u32, 0xFF00_0000] {
            for (write_depth, track) in [(false, false), (false, true), (true, false), (true, true)]
            {
                let label = format!(
                    "FIXED={FIXED} COARSE={COARSE} partial alpha={alpha_or:#x} \
                     depth={write_depth} track={track}"
                );
                let mut probe_cache = init_cache();
                let mut probe_hw = start_hw;
                let mut probe_hz = start_hz;
                let partial_probe = flush_vrs_blend_row::<FIXED, COARSE>(
                    &mut probe_cache,
                    &partial_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut probe_hw,
                    &mut probe_hz,
                );
                assert!(partial_probe.is_none(), "{label}: fast declined");
                let mut got = init_cache();
                let mut got_hw = start_hw;
                let mut got_hz = start_hz;
                let got_tainted = flush_vrs_blend(
                    &mut got,
                    &partial_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut got_hw,
                    &mut got_hz,
                );
                let mut want = init_cache();
                let mut want_hw = start_hw;
                let mut want_hz = start_hz;
                let want_tainted = blend_row_reference::<FIXED>(
                    &mut want,
                    &partial_batch,
                    tile_x,
                    tile_y,
                    VRS_QUADS,
                    write_depth,
                    track,
                    alpha_or,
                    kind,
                    &mut want_hw,
                    &mut want_hz,
                );
                assert_same_state(
                    &got,
                    &want,
                    &got_hw,
                    &want_hw,
                    &got_hz,
                    &want_hz,
                    got_tainted,
                    want_tainted,
                    &label,
                );
            }
        }
        let n = 12usize;
        let short_batch = blend_row_batch(tile_x, tile_y, lx, ly, COARSE, false);
        assert_eq!(
            vrs_opaque_layout_code(&short_batch, n),
            0,
            "short batch layout"
        );
        for (write_depth, track) in [(false, false), (true, false), (true, true)] {
            let mut probe_cache = init_cache();
            let mut probe_hw = start_hw;
            let mut probe_hz = start_hz;
            let short_probe = flush_vrs_blend_row::<FIXED, COARSE>(
                &mut probe_cache,
                &short_batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                0,
                kind,
                &mut probe_hw,
                &mut probe_hz,
            );
            assert!(
                short_probe.is_none(),
                "FIXED={FIXED} COARSE={COARSE} n={n}: fast declined"
            );
            let mut got = init_cache();
            let mut got_hw = start_hw;
            let mut got_hz = start_hz;
            let got_tainted = flush_vrs_blend(
                &mut got,
                &short_batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                0,
                kind,
                &mut got_hw,
                &mut got_hz,
            );
            let mut want = init_cache();
            let mut want_hw = start_hw;
            let mut want_hz = start_hz;
            let want_tainted = blend_row_reference::<FIXED>(
                &mut want,
                &short_batch,
                tile_x,
                tile_y,
                n,
                write_depth,
                track,
                0,
                kind,
                &mut want_hw,
                &mut want_hz,
            );
            let label =
                format!("FIXED={FIXED} COARSE={COARSE} n={n} depth={write_depth} track={track}");
            assert_same_state(
                &got,
                &want,
                &got_hw,
                &want_hw,
                &got_hz,
                &want_hz,
                got_tainted,
                want_tainted,
                &label,
            );
        }
        let (guard_lx, guard_ly) = if COARSE { (1, 4) } else { (0, 31) };
        let guard_batch = blend_row_batch(tile_x, tile_y, guard_lx, guard_ly, COARSE, false);
        let mut probe_cache = init_cache();
        let mut probe_hw = start_hw;
        let mut probe_hz = start_hz;
        let guard_probe = flush_vrs_blend_row::<FIXED, COARSE>(
            &mut probe_cache,
            &guard_batch,
            tile_x,
            tile_y,
            VRS_QUADS,
            true,
            true,
            0,
            kind,
            &mut probe_hw,
            &mut probe_hz,
        );
        assert!(
            guard_probe.is_none(),
            "FIXED={FIXED} COARSE={COARSE}: tracking guard must fall back"
        );
        let mut fast_cache = init_cache();
        let mut fast_hw = start_hw;
        let mut fast_hz = start_hz;
        let guard_row = flush_vrs_blend_row::<FIXED, COARSE>(
            &mut fast_cache,
            &guard_batch,
            tile_x,
            tile_y,
            VRS_QUADS,
            true,
            false,
            0,
            kind,
            &mut fast_hw,
            &mut fast_hz,
        );
        let guard_label = format!("FIXED={FIXED} COARSE={COARSE} guard depth");
        let fast_tainted = guard_row.unwrap_or_else(|| panic!("{guard_label}: fast declined"));
        let mut want_cache = init_cache();
        let mut want_hw = start_hw;
        let mut want_hz = start_hz;
        let want_tainted = blend_row_reference::<FIXED>(
            &mut want_cache,
            &guard_batch,
            tile_x,
            tile_y,
            VRS_QUADS,
            true,
            false,
            0,
            kind,
            &mut want_hw,
            &mut want_hz,
        );
        assert_same_state(
            &fast_cache,
            &want_cache,
            &fast_hw,
            &want_hw,
            &fast_hz,
            &want_hz,
            fast_tainted,
            want_tainted,
            &guard_label,
        );
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn blend_row_fast_path_matches_general_for_fine_and_coarse() {
        for (tile_x, tile_y, lx, ly) in [(3, 5, 0, 0), (3, 5, 0, 30)] {
            for vary_channels in [false, true] {
                check_blend_row_fast::<FIXED_SRC_ALPHA, false>(
                    BlendFastKind::SrcAlpha { alpha_one: false },
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
                check_blend_row_fast::<FIXED_PREMULT, false>(
                    BlendFastKind::Premult,
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
                check_blend_row_fast::<0xFF, false>(
                    BlendFastKind::OneOne,
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
            }
        }
        for (tile_x, tile_y, lx, ly) in [(7, 9, 0, 0), (7, 9, 16, 28)] {
            for vary_channels in [false, true] {
                check_blend_row_fast::<FIXED_SRC_ALPHA, true>(
                    BlendFastKind::SrcAlpha { alpha_one: false },
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
                check_blend_row_fast::<FIXED_PREMULT, true>(
                    BlendFastKind::Premult,
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
                check_blend_row_fast::<0xFF, true>(
                    BlendFastKind::OneOne,
                    tile_x,
                    tile_y,
                    lx,
                    ly,
                    vary_channels,
                );
            }
        }
    }

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[test]
    fn blend_row_fast_path_declines_invalid_batches() {
        check_blend_row_negative::<FIXED_SRC_ALPHA, false>(
            BlendFastKind::SrcAlpha { alpha_one: false },
            3,
            5,
            0,
            0,
        );
        check_blend_row_negative::<FIXED_PREMULT, false>(BlendFastKind::Premult, 3, 5, 0, 0);
        check_blend_row_negative::<0xFF, false>(BlendFastKind::OneOne, 3, 5, 0, 0);
        check_blend_row_negative::<FIXED_SRC_ALPHA, true>(
            BlendFastKind::SrcAlpha { alpha_one: false },
            7,
            9,
            0,
            0,
        );
        check_blend_row_negative::<FIXED_PREMULT, true>(BlendFastKind::Premult, 7, 9, 0, 0);
        check_blend_row_negative::<0xFF, true>(BlendFastKind::OneOne, 7, 9, 0, 0);
    }

    fn varying_program() -> CompiledProgram {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = v_color; }
"#;
        compile_and_link(VS, FS, GlApi::WebGl1, &[]).expect("program links")
    }

    fn clip_vertex(x: f32, y: f32, z: f32, color: [f32; 4]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..4].copy_from_slice(&color);
        v
    }

    fn vrs_depth_occlusion_target(lequal: bool, vrs: bool) -> RenderTarget {
        let prog = varying_program();
        let st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: if lequal {
                    CompareFunc::Lequal
                } else {
                    CompareFunc::Less
                },
                ..DepthState::default()
            },
            ..DrawState::default()
        };
        let tri = |color: [f32; 4]| {
            [
                clip_vertex(-0.5, -0.5, 0.0, color),
                clip_vertex(-0.125, -0.5, 0.0, color),
                clip_vertex(-0.5, -0.125, 0.0, color),
            ]
        };
        let red = tri([1.0, 0.0, 0.0, 1.0]);
        let green = tri([0.0, 1.0, 0.0, 1.0]);
        let mut target = RenderTarget::new(32, 32, true, true).expect("target");
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        let mut vm = ShaderVm::new();
        for verts in [&red, &green] {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                verts,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut target,
                &mut vm,
            );
        }
        target
    }

    #[test]
    fn vrs_depth_occlusion_matches_exact_for_less_and_lequal() {
        for lequal in [false, true] {
            let exact = vrs_depth_occlusion_target(lequal, false);
            let vrs = vrs_depth_occlusion_target(lequal, true);
            assert_eq!(
                exact.depth, vrs.depth,
                "VRS depth diverged for lequal={lequal}"
            );
            assert_eq!(
                exact.primary_rgba8().unwrap(),
                vrs.primary_rgba8().unwrap(),
                "VRS color diverged for lequal={lequal}"
            );
            let expected = if lequal {
                [0, 255, 0, 255]
            } else {
                [255, 0, 0, 255]
            };
            let bytes = exact.primary_rgba8().unwrap();
            let mut covered = 0usize;
            for px in bytes.chunks_exact(4) {
                if px[3] != 0 {
                    covered += 1;
                    assert_eq!(px, expected, "lequal={lequal}");
                }
            }
            assert!(covered > 0, "triangle must cover pixels");
        }
    }

    fn vrs_multi_tri_depth_target(lequal: bool, vrs: bool, near_first: bool) -> RenderTarget {
        let prog = varying_program();
        let st = DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: if lequal {
                    CompareFunc::Lequal
                } else {
                    CompareFunc::Less
                },
                ..DepthState::default()
            },
            ..DrawState::default()
        };
        let tri = |z: f32, color: [f32; 4]| {
            [
                clip_vertex(-0.5, -0.5, z, color),
                clip_vertex(-0.125, -0.5, z, color),
                clip_vertex(-0.5, -0.125, z, color),
            ]
        };
        let near = tri(-0.5, [1.0, 0.0, 0.0, 1.0]);
        let far = tri(0.5, [0.0, 0.0, 1.0, 1.0]);
        let mut verts = Vec::new();
        if near_first {
            verts.extend_from_slice(&near);
            verts.extend_from_slice(&far);
        } else {
            verts.extend_from_slice(&far);
            verts.extend_from_slice(&near);
        }
        let mut target = RenderTarget::new(32, 32, true, true).expect("target");
        let mut raster = Rasterizer::new();
        raster.set_vrs_2x2(vrs);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut target,
            &mut vm,
        );
        target
    }

    #[test]
    fn vrs_multi_tri_depth_rejection_matches_exact() {
        for lequal in [false, true] {
            for near_first in [false, true] {
                let exact = vrs_multi_tri_depth_target(lequal, false, near_first);
                let vrs = vrs_multi_tri_depth_target(lequal, true, near_first);
                assert_eq!(exact.depth, vrs.depth, "depth diverged");
                let exact_px = exact.primary_rgba8().unwrap();
                let vrs_px = vrs.primary_rgba8().unwrap();
                assert_eq!(exact_px, vrs_px, "color diverged");
                let mut covered = 0usize;
                for px in vrs_px.chunks_exact(4) {
                    if px[3] != 0 {
                        covered += 1;
                        assert_eq!(px, [255, 0, 0, 255], "near triangle must win");
                    }
                }
                assert!(covered > 0, "triangles must cover pixels");
            }
        }
    }
}
