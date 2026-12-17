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
            fs_in: Vec::new(),
            outs: [[Lane16::zero(); 4]; MAX_OUTS],
            tape_regs: [Lane16::zero(); 32],
            builtins: Box::new(zero_builtins()),
            zero_builtins: Box::new(zero_builtins()),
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

/// Commits one quad's full-resolution depth into the tile cache and updates Hi-Z tracking.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn vrs_depth_quad(
    cache: &mut TileCache,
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
    let (zl, non_finite) = sanitize_depth_lane_masked(z);
    let zs = zl.to_f32s();
    let (z0, z1, z2, z3) = (zs[0], zs[1], zs[2], zs[3]);
    if m == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
        cache.depth[at0..at0 + 2].copy_from_slice(&[z0, z1]);
        cache.depth[at2..at2 + 2].copy_from_slice(&[z2, z3]);
    } else {
        if m & 1 != 0 {
            cache.depth[at0] = z0;
        }
        if m & 2 != 0 {
            cache.depth[at1] = z1;
        }
        if m & 4 != 0 {
            cache.depth[at2] = z2;
        }
        if m & 8 != 0 {
            cache.depth[at3] = z3;
        }
    }
    track
        && note_block_quad(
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

/// Borrows two distinct rows of a 32-row table, wrapping the second row after row 31.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn split_row_pair<T>(rows: &mut [T], r0: usize, r1: usize) -> (&mut T, &mut T) {
    if r0 < r1 {
        let (head, tail) = rows.split_at_mut(r1);
        (&mut head[r0], &mut tail[0])
    } else {
        let (head, tail) = rows.split_at_mut(r0);
        (&mut tail[0], &mut head[r1])
    }
}

/// Stores one 16-byte color chunk at `off` in a tile row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_color_chunk(row: &mut [u8; 128], off: usize, v: v128) {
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

/// Stores four depth lanes at `off` in a tile depth row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn store_depth_chunk(row: &mut [f32; 32], off: usize, v: v128) {
    let px = Lane4(v).to_f32s();
    row[off..off + 4].copy_from_slice(&px);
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
    let (crow0, crow1) = split_row_pair(color_rows, ly, r1);
    let (depth_rows, _) = depth.as_chunks_mut::<32>();
    let (drow0, drow1) = split_row_pair(depth_rows, ly, r1);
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
            let (z0, nf0) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
            let (z1, nf1) = sanitize_depth_lane_masked(batch.vrs_depth[q + 1]);
            let (z2, nf2) = sanitize_depth_lane_masked(batch.vrs_depth[q + 2]);
            let (z3, nf3) = sanitize_depth_lane_masked(batch.vrs_depth[q + 3]);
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
                if (nf0 | nf1 | nf2 | nf3) != 0 {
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
            let (z0, nf0) = sanitize_depth_lane_masked(batch.vrs_depth[q]);
            let (z1, nf1) = sanitize_depth_lane_masked(batch.vrs_depth[q + 1]);
            let (z2, nf2) = sanitize_depth_lane_masked(batch.vrs_depth[q + 2]);
            let (z3, nf3) = sanitize_depth_lane_masked(batch.vrs_depth[q + 3]);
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
fn vrs_opaque_flush_general_entry(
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
    Some(flush_vrs_opaque_general(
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
    ))
}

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

/// `0` general, `1` fine row, `2` coarse super-quad row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
const VRS_OPAQUE_FLUSH: [VrsOpaqueFlushFn; 3] = [
    vrs_opaque_flush_general_entry,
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

/// Fixed-point VRS quad commit from a pre-packed source word, two pixels per `u16x8`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blend_fixed_vrs_quad_word<const KIND: u8>(
    cache: &mut TileCache,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    word: u32,
    qm: u32,
) {
    let src = u16x8_extend_low_u8x16(u64x2(u64::from(word) | (u64::from(word) << 32), 0));
    if qm == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
        let color = cache.color.as_flattened_mut();
        let b0 = at0 * 4;
        let b2 = at2 * 4;
        let top = u64::from_le_bytes(color[b0..b0 + 8].try_into().unwrap());
        let bot = u64::from_le_bytes(color[b2..b2 + 8].try_into().unwrap());
        let dst = u64x2(top, bot);
        let out01 = blend_fixed_pair_u16_const::<KIND>(src, u16x8_extend_low_u8x16(dst));
        let out23 = blend_fixed_pair_u16_const::<KIND>(src, u16x8_extend_high_u8x16(dst));
        let bytes = u8x16_narrow_i16x8(out01, out23);
        let bytes = v128_or(bytes, i32x4_splat(alpha_or as i32));
        let top_out = i64x2_extract_lane::<0>(bytes) as u64;
        let bot_out = i64x2_extract_lane::<1>(bytes) as u64;
        color[b0..b0 + 8].copy_from_slice(&top_out.to_le_bytes());
        color[b2..b2 + 8].copy_from_slice(&bot_out.to_le_bytes());
        return;
    }
    let dst01 = fixed_dst_pair_at(cache, at0)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at0], cache.color[at1]));
    let dst23 = fixed_dst_pair_at(cache, at2)
        .unwrap_or_else(|| fixed_dst_pair(cache.color[at2], cache.color[at3]));
    let fixed = match KIND {
        FIXED_SRC_ALPHA => BlendFixedKind::SrcAlpha { alpha_one: false },
        FIXED_SRC_ALPHA_ONE_ALPHA => BlendFixedKind::SrcAlpha { alpha_one: true },
        FIXED_PREMULT => BlendFixedKind::Premult,
        FIXED_SRC_ALPHA_ONE => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::SrcAlpha,
        },
        FIXED_SRC_ALPHA_ONE_ALPHA_ONE => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::One,
        },
        _ => BlendFixedKind::SrcAlphaOne {
            alpha: SrcAlphaOneAlpha::Keep,
        },
    };
    let out01 = blend_fixed_pair_u16(fixed, src, dst01);
    let out23 = blend_fixed_pair_u16(fixed, src, dst23);
    let (p0, p1) = narrow_fixed_pair(out01);
    let (p2, p3) = narrow_fixed_pair(out23);
    let words = [
        u32::from_le_bytes(p0) | alpha_or,
        u32::from_le_bytes(p1) | alpha_or,
        u32::from_le_bytes(p2) | alpha_or,
        u32::from_le_bytes(p3) | alpha_or,
    ];
    let ats = [at0, at1, at2, at3];
    let mut bits = qm;
    while bits != 0 {
        let li = (bits.trailing_zeros() as usize) & 3;
        bits &= bits - 1;
        if let (Some(&at), Some(&w)) = (ats.get(li), words.get(li)) {
            if let Some(px) = cache.color.get_mut(at) {
                *px = w.to_le_bytes();
            }
        }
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
        if let Some(tainted) = VRS_OPAQUE_FLUSH[0](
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
        return false;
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

/// General opaque VRS commit for partial, non-contiguous, or boundary batches.
#[inline(never)]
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
    let mut tainted = false;
    let mut lo = 0u64;
    let mut hi = 0u64;
    for q in 0..n {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        if lane == 0 {
            let [w0, w1, w2, w3] = pack_rgba8_quad_or_words(
                batch.outs[0][0].0[slot],
                batch.outs[0][1].0[slot],
                batch.outs[0][2].0[slot],
                batch.outs[0][3].0[slot],
                alpha_or,
            );
            lo = u64::from(w0) | (u64::from(w1) << 32);
            hi = u64::from(w2) | (u64::from(w3) << 32);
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
                cache,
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
        let pick = 0u64.wrapping_sub(u64::from((lane >> 1) as u32));
        let pair = lo ^ ((lo ^ hi) & pick);
        let word = (pair >> ((lane & 1) << 5)) as u32;
        if m == 0xF && at0 != TILE_MASK && at2 != TILE_MASK {
            let dup = u64::from(word) | (u64::from(word) << 32);
            let bytes = dup.to_le_bytes();
            let color = cache.color.as_flattened_mut();
            let b0 = at0 * 4;
            color[b0..b0 + 8].copy_from_slice(&bytes);
            let b2 = at2 * 4;
            color[b2..b2 + 8].copy_from_slice(&bytes);
        } else {
            let px = word.to_le_bytes();
            if m & 1 != 0 {
                cache.color[at0] = px;
            }
            if m & 2 != 0 {
                cache.color[at1] = px;
            }
            if m & 4 != 0 {
                cache.color[at2] = px;
            }
            if m & 8 != 0 {
                cache.color[at3] = px;
            }
        }
    }
    tainted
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
    let mut tainted = false;
    let mut slot_fixed = false;
    let (mut lo, mut hi) = (0u64, 0u64);
    for q in 0..n {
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
                cache,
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
                r = lane_of(batch.outs[0][0].0[slot], lane);
                g = lane_of(batch.outs[0][1].0[slot], lane);
                b = lane_of(batch.outs[0][2].0[slot], lane);
                a = lane_of(batch.outs[0][3].0[slot], lane);
                let src = Lane4::from_f32s(r, g, b, a);
                if channels_in_unit(src) {
                    let packed = pack_u8_lanes_unit(src);
                    let bytes = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 0, 0, 0, 0, 0, 0, 0>(
                        packed, packed,
                    );
                    word = i32x4_extract_lane::<0>(bytes) as u32;
                    use_word = true;
                }
            }
            if use_word {
                blend_fixed_vrs_quad_word::<FIXED>(cache, at0, at1, at2, at3, alpha_or, word, m);
                continue;
            }
            blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
        } else {
            let r = lane_of(batch.outs[0][0].0[slot], lane);
            let g = lane_of(batch.outs[0][1].0[slot], lane);
            let b = lane_of(batch.outs[0][2].0[slot], lane);
            let a = lane_of(batch.outs[0][3].0[slot], lane);
            blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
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
                cache,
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
        blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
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
        let p0 = blend(cache.color[at0]);
        let p1 = blend(cache.color[at1]);
        let p2 = blend(cache.color[at2]);
        let p3 = blend(cache.color[at3]);
        cache.color[at0] = p0;
        cache.color[at1] = p1;
        cache.color[at2] = p2;
        cache.color[at3] = p3;
        return;
    }
    if qm & 1 != 0 {
        cache.color[at0] = blend(cache.color[at0]);
    }
    if qm & 2 != 0 {
        cache.color[at1] = blend(cache.color[at1]);
    }
    if qm & 4 != 0 {
        cache.color[at2] = blend(cache.color[at2]);
    }
    if qm & 8 != 0 {
        cache.color[at3] = blend(cache.color[at3]);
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
    blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, qm);
}
