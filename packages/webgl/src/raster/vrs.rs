// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::i64x2_extract_lane;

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
fn blend_fast_vrs_quad_fixed_word(
    cache: &mut TileCache,
    fixed: BlendFixedKind,
    at0: usize,
    at1: usize,
    at2: usize,
    at3: usize,
    alpha_or: u32,
    word: u32,
    qm: u32,
) {
    let pair = u64::from(word) | (u64::from(word) << 32);
    let src = u16x8_extend_low_u8x16(u64x2(pair, 0));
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
    } else {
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
    let n = n.min(VRS_QUADS);
    let mut tainted = false;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let fixed_kind = blend_fixed_kind(kind);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let has_fixed = fixed_kind.is_some();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let fixed_for_word = fixed_kind.unwrap_or(BlendFixedKind::Premult);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let mut slot_fixed = false;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let (mut lo, mut hi) = (0u64, 0u64);
    for q in 0..n {
        let slot = (q >> 2) & QUAD_MASK;
        let lane = q & 3;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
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
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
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
                if has_fixed {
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
            }
            if use_word {
                blend_fast_vrs_quad_fixed_word(
                    cache,
                    fixed_for_word,
                    at0,
                    at1,
                    at2,
                    at3,
                    alpha_or,
                    word,
                    m,
                );
                continue;
            }
            blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let r = lane_of(batch.outs[0][0].0[slot], lane);
            let g = lane_of(batch.outs[0][1].0[slot], lane);
            let b = lane_of(batch.outs[0][2].0[slot], lane);
            let a = lane_of(batch.outs[0][3].0[slot], lane);
            blend_fast_vrs_quad_float(cache, kind, at0, at1, at2, at3, alpha_or, r, g, b, a, m);
        }
    }
    tainted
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
