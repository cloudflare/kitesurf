// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{i32x4_shuffle, u64x2};

/// Broadcasts two adjacent varying constants from one 64-bit load on wasm32 SIMD.
#[inline(always)]
fn splat_pair(a: f32, d1: f32) -> (Lane4, Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let lo = u64::from(a.to_bits()) | (u64::from(d1.to_bits()) << 32);
        let v = u64x2(lo, 0);
        (
            Lane4(i32x4_shuffle::<0, 0, 0, 0>(v, v)),
            Lane4(i32x4_shuffle::<1, 1, 1, 1>(v, v)),
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        (Lane4::splat_f32(a), Lane4::splat_f32(d1))
    }
}

/// The arena stores one interleaved `(v0, (v1-v0)*iw1, (v2-v0)*iw2)` triple per varying
/// slot, so a quad reads three adjacent floats and needs two weights, not three.
#[inline(always)]
pub(super) fn vary_triple(vary: &[f32], base: usize, slot: usize) -> (f32, f32, f32) {
    let at = base + 3 * slot;
    (
        vary.get(at).copied().unwrap_or(0.0),
        vary.get(at + 1).copied().unwrap_or(0.0),
        vary.get(at + 2).copied().unwrap_or(0.0),
    )
}

/// Perspective-correct varying from the interleaved triple at `slot`, with the per-quad
/// weights `pw1 = w1/inv_w` and `pw2 = w2/inv_w` already scaled by the stored `iw`.
/// Both products are fused (`d2*pw2 + d1*pw1 + v0`), so a varying costs two `vfmadd`s.
#[inline(always)]
pub(super) fn interp_varying(
    vary: &[f32],
    base: usize,
    slot: usize,
    pw1: Lane4,
    pw2: Lane4,
) -> Lane4 {
    let (v0, d1, d2) = vary_triple(vary, base, slot);
    let base = Lane4::splat_f32(d1).mul_add(pw1, Lane4::splat_f32(v0));
    Lane4::splat_f32(d2).mul_add(pw2, base)
}

/// Per-triangle lane constants `[splat(v0), splat(v1 - v0), splat(v2 - v0)]` for one
/// linearly interpolated attribute, so a quad only needs two mul/add pairs.
pub(super) type Triple = [Lane4; 3];

/// Per-draw predicates `quad` branches on, loaded once per triangle instead of per quad.
const QUAD_PATH_A: u32 = 1 << 0;
const QUAD_GENERIC: u32 = 1 << 1;
const QUAD_NEEDS_Z: u32 = 1 << 2;
const QUAD_SKIP_WEIGHTS: u32 = 1 << 3;
const QUAD_USES_DISCARD: u32 = 1 << 4;
const QUAD_HAS_PIXEL_TEST: u32 = 1 << 5;
const QUAD_VRS: u32 = 1 << 6;
const QUAD_PENDING_PLANES: u32 = 1 << 7;

/// Splats the two-weight form of a per-vertex triple once per triangle, not per quad.
#[inline(always)]
pub(super) fn tri_lane(v: [f32; 3]) -> Triple {
    [
        Lane4::splat_f32(v[0]),
        Lane4::splat_f32(v[1] - v[0]),
        Lane4::splat_f32(v[2] - v[0]),
    ]
}

/// Perspective-correct reciprocal `1/w`, clamped away from zero.
#[inline(always)]
pub(super) fn inv_w_of(c: &Triple, w1: Lane4, w2: Lane4) -> Lane4 {
    let mut inv_w = c[0].add(w1.mul(c[1])).add(w2.mul(c[2]));
    if inv_w.le(Lane4::zero()).mask_any() {
        inv_w = inv_w.max(Lane4::splat_f32(f32::MIN_POSITIVE));
    }
    inv_w
}

/// Window `z` from pre-splatted per-triangle lane constants.
#[inline(always)]
pub(super) fn interp_depth_lane(zc: &Triple, w1: Lane4, w2: Lane4, bias: f32) -> Lane4 {
    let z = zc[0].add(w1.mul(zc[1])).add(w2.mul(zc[2]));
    if bias != 0.0 {
        z.add(Lane4::splat_f32(bias))
    } else {
        z
    }
}

impl Default for ZlessTri {
    fn default() -> Self {
        Self {
            ea: [Lane4::zero(); 3],
            eb: [Lane4::zero(); 3],
            ec: [Lane4::zero(); 3],
            ey: [Lane4::zero(); 3],
            zc: [Lane4::zero(); 3],
            iwc: [Lane4::zero(); 3],
            const_inv_inv_w: None,
            inv_area: Lane4::zero(),
            eth: [Lane4::zero(); 3],
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            x_bias: Lane4::from_f32s(0.5, 1.5, 0.5, 1.5),
            y_bias: Lane4::from_f32s(0.5, 0.5, 1.5, 1.5),
            inv_w: Lane4::zero(),
            bias: 0.0,
            zero_i: 0,
            zero: Lane4::zero(),
            one: Lane4::splat_f32(1.0),
            min_pos: Lane4::splat_f32(f32::MIN_POSITIVE),
            two: Lane4::splat_f32(2.0),
            sink: 0,
        }
    }
}

/// Sample x coordinates of the 2x2 quad whose top-left pixel is `qx`, from lane offsets.
/// The zero addend is loaded from `zless` so the coordinate conversion cannot be hoisted
/// across a flush or queue call and spilled; adding `0` leaves the coordinate bit-exact.
#[inline(always)]
pub(super) fn quad_xs(qx: i32, zless: &ZlessTri) -> Lane4 {
    Lane4::splat_f32(qx.wrapping_add(zless.zero_i) as f32).add(zless.x_bias)
}

/// Sample y coordinates of the 2x2 quad whose top-left pixel is `qy`, from lane offsets.
#[inline(always)]
pub(super) fn quad_ys(qy: i32, zless: &ZlessTri) -> Lane4 {
    Lane4::splat_f32(qy.wrapping_add(zless.zero_i) as f32).add(zless.y_bias)
}

/// `1 / gl_FragCoord.w` when all three vertices share one positive reciprocal `w`.
#[inline(always)]
pub(super) fn tri_const_inv_inv_w(iw: [f32; 3]) -> Option<Lane4> {
    let bits = iw.map(f32::to_bits);
    if iw[0] > 0.0 && bits[0] == bits[1] && bits[1] == bits[2] {
        Some(Lane4::splat_f32(1.0 / iw[0]))
    } else {
        None
    }
}

/// Splats the per-triangle constants once per tile-triangle. Outlined so the splats are
/// built after the caller's pending-batch flush instead of spilling across it.
#[inline(never)]
pub(super) fn zless_tri(
    zless: &mut ZlessTri,
    tri: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    let edges = tri.edges();
    let iw = tri.inv_w;
    let const_inv_inv_w = tri_const_inv_inv_w(iw);
    // The lane-offset and identity fields are set once by `Default` and never change.
    zless.ea = [
        Lane4::splat_f32(edges[0].a),
        Lane4::splat_f32(edges[1].a),
        Lane4::splat_f32(edges[2].a),
    ];
    zless.eb = [
        Lane4::splat_f32(edges[0].b),
        Lane4::splat_f32(edges[1].b),
        Lane4::splat_f32(edges[2].b),
    ];
    zless.ec = [
        Lane4::splat_f32(edges[0].c),
        Lane4::splat_f32(edges[1].c),
        Lane4::splat_f32(edges[2].c),
    ];
    zless.ey = [Lane4::zero(); 3];
    zless.zc = tri_lane(tri.z);
    zless.iwc = tri_lane(iw);
    zless.const_inv_inv_w = const_inv_inv_w;
    zless.inv_area = Lane4::splat_f32(tri.inv_area);
    zless.eth = edge_thresholds(&edges);
    zless.x0 = x0;
    zless.y0 = y0;
    zless.x1 = x1;
    zless.y1 = y1;
    zless.inv_w = Lane4::splat_f32(iw[0]);
    zless.bias = tri.depth_bias;
    zless.sink = 0;
}

/// True when the triangle's depth and edge planes are all finite for a covered-tile walk.
#[inline(never)]
fn tri_depth_finite(tri: &PreparedTri, bias: f32) -> bool {
    let edges = tri.edges();
    tri.z.iter().all(|z| z.is_finite())
        && bias.is_finite()
        && tri.inv_area.is_finite()
        && edges
            .iter()
            .all(|e| e.a.is_finite() && e.b.is_finite() && e.c.is_finite())
}

/// Clipped tile-local AABB of one triangle, returned scalar so the dispatch keeps no
/// vector bounds live across its calls.
#[inline(never)]
pub(super) fn tri_bounds(tri: &PreparedTri, tile: Rect) -> (i32, i32, i32, i32) {
    (
        tri.min[0].max(tile.x),
        tri.min[1].max(tile.y),
        tri.max[0].min(tile.x + tile.w),
        tri.max[1].min(tile.y + tile.h),
    )
}

/// Per-lane coverage of one quad from the clipped box alone, used when the triangle is
/// proved to cover every sample inside that box.
#[inline(always)]
pub(super) fn quad_cov_bounds(qx: i32, qy: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> u32 {
    let mut cov = 0xFu32;
    if qx < x0 {
        cov &= !0b0101;
    }
    if qx + 1 >= x1 {
        cov &= !0b1010;
    }
    if qy < y0 {
        cov &= !0b0011;
    }
    if qy + 1 >= y1 {
        cov &= !0b1100;
    }
    cov
}

/// Tile-local base index of row `row` folded into the cache with the flat tile mask.
#[inline(always)]
fn depth_row_base(row: i32) -> usize {
    ((row as usize) << 5) & TILE_MASK
}

/// Loads one cached depth quad at tile-local `(col, row)` with `row_base` already masked.
/// Interior quads read two adjacent pairs; boundary quads fold each coordinate into the tile.
#[inline(always)]
fn cached_depth_quad(
    cache: &TileCache,
    row: i32,
    row_base: usize,
    col: i32,
    interior: bool,
) -> Lane4 {
    if interior {
        let idx = (row_base + col as usize) & TILE_MASK;
        Lane4::from_f32s(
            cache.depth[idx],
            cache.depth[(idx + 1) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE) & TILE_MASK],
            cache.depth[(idx + TILE_STRIDE + 1) & TILE_MASK],
        )
    } else {
        let c0 = (col as usize) & (TILE_SIZE as usize - 1);
        let c1 = ((col + 1) as usize) & (TILE_SIZE as usize - 1);
        let r0 = ((row as usize) & (TILE_SIZE as usize - 1)) * TILE_STRIDE;
        let r1 = (((row + 1) as usize) & (TILE_SIZE as usize - 1)) * TILE_STRIDE;
        Lane4::from_f32s(
            cache.depth[(r0 + c0) & TILE_MASK],
            cache.depth[(r0 + c1) & TILE_MASK],
            cache.depth[(r1 + c0) & TILE_MASK],
            cache.depth[(r1 + c1) & TILE_MASK],
        )
    }
}

/// Loads one cached depth quad from pre-masked `row0`/`row1` bases, pairing each row load.
#[inline(always)]
fn cached_depth_quad_pair(
    cache: &TileCache,
    row0: usize,
    row1: usize,
    col: i32,
    interior: bool,
) -> Lane4 {
    if interior {
        let idx = row0 + col as usize;
        let idx1 = row1 + col as usize;
        if let (Some(&[a, b]), Some(&[c, d])) = (
            cache.depth.get(idx..idx + 2),
            cache.depth.get(idx1..idx1 + 2),
        ) {
            return Lane4::from_f32s(a, b, c, d);
        }
    }
    let c0 = (col as usize) & (TILE_SIZE as usize - 1);
    let c1 = ((col + 1) as usize) & (TILE_SIZE as usize - 1);
    Lane4::from_f32s(
        cache.depth[(row0 + c0) & TILE_MASK],
        cache.depth[(row0 + c1) & TILE_MASK],
        cache.depth[(row1 + c0) & TILE_MASK],
        cache.depth[(row1 + c1) & TILE_MASK],
    )
}

/// Loads four adjacent depth values of one covered-tile strip from the cache.
#[inline(always)]
fn load_depth_row4(cache: &TileCache, idx: usize) -> Lane4 {
    let idx = idx & (TILE_PIXELS - 4);
    let Some(&[a, b, c, d]) = cache.depth.get(idx..idx + 4) else {
        return Lane4::splat_f32(1.0);
    };
    Lane4::from_f32s(a, b, c, d)
}

/// Stores four adjacent depth values of one covered-tile strip into the cache.
#[inline(always)]
fn store_depth_row4(cache: &mut TileCache, idx: usize, z: Lane4) {
    let idx = idx & (TILE_PIXELS - 4);
    let Some(dst) = cache.depth.get_mut(idx..idx + 4) else {
        return;
    };
    dst.copy_from_slice(&z.to_f32s());
}

/// Average of the four lanes of a full VRS quad, in the scalar left-to-right order so the
/// centre barycentrics stay bit-identical.
#[inline(always)]
fn quad_center_lane(w: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use core::arch::wasm32::{f32x4_add, f32x4_extract_lane, f32x4_mul, f32x4_splat, i32x4_shuffle};
        let s = f32x4_add(w.0, i32x4_shuffle::<1, 1, 1, 1>(w.0, w.0));
        let s = f32x4_add(s, i32x4_shuffle::<2, 2, 2, 2>(w.0, w.0));
        let s = f32x4_add(s, i32x4_shuffle::<3, 3, 3, 3>(w.0, w.0));
        f32x4_extract_lane::<0>(f32x4_mul(s, f32x4_splat(0.25)))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = w.to_f32s();
        (((v[0] + v[1]) + v[2]) + v[3]) * 0.25
    }
}

/// Outlined batch slot fill for one passing read-only fine quad, keeping the walker's
/// frame small while the batch lives in its own register allocation.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn queue_read_only_quad(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    qx: i32,
    qy: i32,
    cov_bits: u32,
    ok_bits: u32,
    w1: Lane4,
    w2: Lane4,
    z: Lane4,
    row_mask: u32,
    src: &[f32],
) {
    r.queue_fine_quad_inline(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, row_mask, src);
}

/// One quad of the read-only early-Z walk, monomorphized on whether the tile cache exists
/// so the hot cached path keeps its loaded depth in a register. `covered`, `interior`, and
/// `finite_depth` pack into `flags` bit 0, 1, and 2 so every (CMP, VRS) monomorphization is
/// shared by both `COVERED` variants and stays out of line.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn read_only_quad_impl<const CMP: u8, const VRS: bool, const CACHED: bool>(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    src: &[f32],
    qx: i32,
    qy: i32,
    flags: u32,
) {
    let covered = flags & 1 != 0;
    let interior = flags & 2 != 0;
    let finite_depth = flags & 4 != 0;
    let tile_x = r.tile.x;
    let tile_y = r.tile.y;
    let row = qy - tile_y;
    let lx = qx - tile_x;
    let qf = qx as f32;
    let xs = Lane4::from_f32s(qf + 0.5, qf + 1.5, qf + 0.5, qf + 1.5);
    let (cov_bits, e0, e2) = if covered {
        let mut cov = 0xF;
        if !interior {
            let (bx0, by0, bx1, by1) = (r.zless.x0, r.zless.y0, r.zless.x1, r.zless.y1);
            if qx < bx0 {
                cov &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov &= !0b1010;
            }
            if qy < by0 {
                cov &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov &= !0b1100;
            }
            if cov == 0 {
                return;
            }
        }
        let e0 = xs.mul(r.zless.ea[0]).add(r.zless.ey[0]);
        let e2 = xs.mul(r.zless.ea[2]).add(r.zless.ey[2]);
        (cov, e0, e2)
    } else {
        let e0 = xs.mul(r.zless.ea[0]).add(r.zless.ey[0]);
        let e1 = xs.mul(r.zless.ea[1]).add(r.zless.ey[1]);
        let e2 = xs.mul(r.zless.ea[2]).add(r.zless.ey[2]);
        let mut cov = e0
            .ge(r.zless.eth[0])
            .and(e1.ge(r.zless.eth[1]))
            .and(e2.ge(r.zless.eth[2]))
            .bitmask();
        if cov == 0 {
            return;
        }
        if !interior {
            let (bx0, by0, bx1, by1) = (r.zless.x0, r.zless.y0, r.zless.x1, r.zless.y1);
            if qx < bx0 {
                cov &= !0b0101;
            }
            if qx + 1 >= bx1 {
                cov &= !0b1010;
            }
            if qy < by0 {
                cov &= !0b0011;
            }
            if qy + 1 >= by1 {
                cov &= !0b1100;
            }
            if cov == 0 {
                return;
            }
        }
        (cov, e0, e2)
    };
    let inv_area = r.zless.inv_area;
    let w2 = e0.mul(inv_area);
    let w1 = e2.mul(inv_area);
    let z = interp_depth_lane(&r.zless.zc, w1, w2, r.zless.bias);
    let row0 = depth_row_base(row);
    let row1 = depth_row_base(row + 1);
    let cur = if CACHED {
        let Some(cache) = r.cache.as_deref() else {
            return;
        };
        cached_depth_quad_pair(cache, row0, row1, lx, interior)
    } else if interior {
        r.load_depth_quad_cache_interior(qx, qy)
    } else {
        r.load_depth_quad_cache_boundary(qx, qy)
    };
    let zl = if finite_depth {
        z.max(Lane4::zero()).min(Lane4::splat_f32(1.0))
    } else {
        sanitize_depth_lane(z)
    };
    let pass = if CMP == READ_ONLY_EQUAL {
        zl.eq(cur)
    } else if CMP == READ_ONLY_GREATER {
        zl.gt(cur)
    } else {
        zl.ge(cur)
    };
    let ok_bits = cov_bits & pass.bitmask();
    if ok_bits == 0 {
        return;
    }
    #[cfg(test)]
    {
        r.read_only_zless_quads += 1;
    }
    let row_bits = 1u32 << ((row as u32) & (TILE_SIZE as u32 - 1));
    let next_row_bits = 1u32 << (((row + 1) as u32) & (TILE_SIZE as u32 - 1));
    let m0 = 0u32.wrapping_sub(u32::from(ok_bits & 0b0011 != 0));
    let m1 = 0u32.wrapping_sub(u32::from(ok_bits & 0b1100 != 0));
    let row_mask = (row_bits & m0) | (next_row_bits & m1);
    if VRS {
        let q = r.batch.vrs_quads;
        let lane = q & 3;
        let stage_len = r.batch.vrs_stage_len;
        if stage_len == 0 {
            r.batch.vrs_stage_start = q;
        }
        let (c1, c2) = if ok_bits == 0xF {
            (quad_center_lane(w1), quad_center_lane(w2))
        } else {
            let w1s = w1.to_f32s();
            let w2s = w2.to_f32s();
            match (ok_bits.trailing_zeros() as usize) & 3 {
                0 => (w1s[0], w2s[0]),
                1 => (w1s[1], w2s[1]),
                2 => (w1s[2], w2s[2]),
                _ => (w1s[3], w2s[3]),
            }
        };
        r.batch.vrs_stage_c1[lane] = c1;
        r.batch.vrs_stage_c2[lane] = c2;
        r.batch.vrs_stage_len = stage_len + 1;
        r.batch.vrs_pos[q] = pack_vrs_origin(qx, qy);
        r.batch.vrs_mask[q] = (cov_bits as u16 & 0xFF) | ((ok_bits as u16 & 0xFF) << 8);
        r.batch.vrs_rows |= row_mask;
        r.batch.vrs_depth[q] = z;
        r.batch.cov |= 1 << q;
        let next = q + 1;
        r.batch.vrs_quads = next;
        #[cfg(test)]
        {
            r.vrs_quads_pushed += 1;
        }
        if lane == 3 {
            r.finish_vrs_stage(tri, src);
            if next == VRS_QUADS {
                r.flush();
            }
        }
    } else {
        queue_read_only_quad(r, tri, qx, qy, cov_bits, ok_bits, w1, w2, z, row_mask, src);
    }
}

/// Cached-tile entry for one read-only early-Z quad, shared by every `COVERED` variant.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn read_only_quad<const CMP: u8, const VRS: bool>(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    src: &[f32],
    qx: i32,
    qy: i32,
    flags: u32,
) {
    if r.cache.is_none() {
        read_only_quad_uncached::<CMP, VRS>(r, tri, src, qx, qy, flags);
        return;
    }
    read_only_quad_impl::<CMP, VRS, true>(r, tri, src, qx, qy, flags);
}

/// Cache-less fallback for the read-only early-Z walk, outlined so the hot path is cache-only.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn read_only_quad_uncached<const CMP: u8, const VRS: bool>(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    src: &[f32],
    qx: i32,
    qy: i32,
    flags: u32,
) {
    read_only_quad_impl::<CMP, VRS, false>(r, tri, src, qx, qy, flags);
}

/// Runtime-indexed read-only span dispatch, so `wasm-opt` keeps each span out of the
/// `tile_walk_*` dispatcher and gives every monomorphization its own frame.
type ReadOnlySpanFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32, u16);

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn read_only_span_entry<const COVERED: bool, const CMP: u8, const VRS: bool>(
    r: &mut Raster<'_>,
    tri: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    skip_blocks: u16,
) {
    r.read_only_span::<COVERED, CMP, VRS>(tri, x0, y0, x1, y1, skip_blocks);
}

/// Index is `(covered << 1) | vrs`.
const READ_ONLY_SPANS_EQUAL: [ReadOnlySpanFn; 4] = [
    read_only_span_entry::<false, READ_ONLY_EQUAL, false>,
    read_only_span_entry::<false, READ_ONLY_EQUAL, true>,
    read_only_span_entry::<true, READ_ONLY_EQUAL, false>,
    read_only_span_entry::<true, READ_ONLY_EQUAL, true>,
];
const READ_ONLY_SPANS_GREATER: [ReadOnlySpanFn; 4] = [
    read_only_span_entry::<false, READ_ONLY_GREATER, false>,
    read_only_span_entry::<false, READ_ONLY_GREATER, true>,
    read_only_span_entry::<true, READ_ONLY_GREATER, false>,
    read_only_span_entry::<true, READ_ONLY_GREATER, true>,
];
const READ_ONLY_SPANS_GEQUAL: [ReadOnlySpanFn; 4] = [
    read_only_span_entry::<false, READ_ONLY_GEQUAL, false>,
    read_only_span_entry::<false, READ_ONLY_GEQUAL, true>,
    read_only_span_entry::<true, READ_ONLY_GEQUAL, false>,
    read_only_span_entry::<true, READ_ONLY_GEQUAL, true>,
];

type EqualHizSkipFn = for<'a> fn(&Raster<'a>, &PreparedTri, i32, i32, i32, i32) -> u16;

fn equal_hiz_skip_a(r: &Raster<'_>, tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> u16 {
    r.equal_hiz_skip_mask(tri, x0, y0, x1, y1)
}

fn equal_hiz_skip_b(r: &Raster<'_>, tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> u16 {
    r.equal_hiz_skip_mask(tri, x0, y0, x1, y1)
}

/// Duplicated across the runtime VRS bit so `wasm-opt` keeps the skip out of the dispatcher.
const EQUAL_HIZ_SKIP: [EqualHizSkipFn; 2] = [equal_hiz_skip_a, equal_hiz_skip_b];

impl<'a> Raster<'a> {
    /// Early-Z read-only depth walk (`EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)`):
    /// the SIMD compare runs before queueing, so occluded quads skip shading and the
    /// flush writes color only.
    #[inline(never)]
    pub(super) fn tile_tri_read_only_zless<const CMP: u8>(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
    ) {
        self.begin_tri();
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        let skip_blocks = if CMP == READ_ONLY_EQUAL {
            EQUAL_HIZ_SKIP[usize::from(self.vrs)](self, tri, x0, y0, x1, y1)
        } else {
            0
        };
        let covered = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        let code = (usize::from(covered) << 1) | usize::from(self.vrs);
        if CMP == READ_ONLY_EQUAL {
            READ_ONLY_SPANS_EQUAL[code](self, tri, x0, y0, x1, y1, skip_blocks);
        } else if CMP == READ_ONLY_GREATER {
            READ_ONLY_SPANS_GREATER[code](self, tri, x0, y0, x1, y1, skip_blocks);
        } else {
            READ_ONLY_SPANS_GEQUAL[code](self, tri, x0, y0, x1, y1, skip_blocks);
        }
        self.finish_staged_vrs(tri);
    }

    /// 8x8 blocks whose depth max is strictly below the triangle's minimum depth, so no
    /// `EQUAL` sample can match. Uses the target's persisted bound, else the tile depth.
    #[inline(never)]
    pub(super) fn equal_hiz_skip_mask(
        &self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) -> u16 {
        let mut min_z = tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias;
        if !min_z.is_finite() {
            return 0;
        }
        min_z = min_z.clamp(0.0, 1.0);
        let tile = *self.tile;
        let (tx, ty) = (tile.x, tile.y);
        if tx >= 0 && ty >= 0 && (tx & (TILE_SIZE - 1)) == 0 && (ty & (TILE_SIZE - 1)) == 0 {
            if let Some(hiz) = self
                .target
                .tile_hiz_max((tx / TILE_SIZE) as usize, (ty / TILE_SIZE) as usize)
            {
                let mut mask = 0u16;
                for (i, &max_z) in hiz.iter().enumerate() {
                    if hiz_rejects(min_z, max_z, true) {
                        mask |= 1u16 << i;
                    }
                }
                return mask;
            }
        }
        let Some(cache) = self.cache.as_ref() else {
            return 0;
        };
        let lx0 = (x0 - tx).clamp(0, TILE_SIZE);
        let ly0 = (y0 - ty).clamp(0, TILE_SIZE);
        let lx1 = (x1 - tx).clamp(0, TILE_SIZE);
        let ly1 = (y1 - ty).clamp(0, TILE_SIZE);
        if lx0 >= lx1 || ly0 >= ly1 {
            return 0;
        }
        let bx0 = (lx0 >> 3) as u32;
        let bx1 = ((lx1 - 1) >> 3) as u32;
        let by0 = (ly0 >> 3) as u32;
        let by1 = ((ly1 - 1) >> 3) as u32;
        let mut mask = 0u16;
        for by in by0..=by1 {
            let r0 = (by << 3).max(ly0 as u32) as usize;
            let r1 = ((by << 3) + 8).min(ly1 as u32) as usize;
            for bx in bx0..=bx1 {
                let c0 = (bx << 3).max(lx0 as u32) as usize;
                let c1 = ((bx << 3) + 8).min(lx1 as u32) as usize;
                let mut max_z = f32::NEG_INFINITY;
                for r in r0..r1 {
                    let base = r * TILE_STRIDE;
                    for c in c0..c1 {
                        max_z = max_z.max(cache.depth[(base + c) & TILE_MASK]);
                    }
                }
                if hiz_rejects(min_z, max_z, true) {
                    mask |= 1u16 << (((by << 2) | bx) & 15);
                }
            }
        }
        mask
    }

    /// One clipped box of the read-only early-Z walk, row by row.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_only_span<const COVERED: bool, const CMP: u8, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        skip_blocks: u16,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let edges = tri.edges();
        let finite_depth = tri.z.iter().all(|z| z.is_finite())
            && self.zless.bias.is_finite()
            && tri.inv_area.is_finite()
            && edges
                .iter()
                .all(|e| e.a.is_finite() && e.b.is_finite() && e.c.is_finite());
        let (tile_x, tile_y) = (self.tile.x, self.tile.y);
        let x_blocks = if skip_blocks != 0 {
            let bx0 = ((x0 - tile_x) >> 3) as u32;
            let bx1 = ((x1 - 1 - tile_x) >> 3) as u32;
            ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0
        } else {
            0
        };
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let base_flags = u32::from(COVERED) | (u32::from(finite_depth) << 2);
        self.batch.front = tri.front_facing;
        let mut qy = y0 & !1;
        while qy < y1 {
            let row = qy - tile_y;
            if skip_blocks != 0 && (row as u32) < TILE_SIZE as u32 && (row & 7) == 0 {
                let by = (row >> 3) as u32;
                let block_row = x_blocks << (by << 2);
                if skip_blocks & block_row == block_row {
                    #[cfg(test)]
                    {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        if let Some(cache) = self.cache.as_mut() {
                            cache.hiz_skips += rows * cols;
                        }
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            while qx < x1 {
                let lx = qx - tile_x;
                if skip_blocks != 0
                    && (lx & 7) != 7
                    && (row & 7) != 7
                    && skip_blocks & (1 << ((((row >> 3) << 2) | (lx >> 3)) as usize & 15)) != 0
                {
                    #[cfg(test)]
                    {
                        if let Some(cache) = self.cache.as_mut() {
                            cache.hiz_skips += 1;
                        }
                    }
                    qx += 2;
                    continue;
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                let flags = base_flags | (u32::from(interior) << 1);
                read_only_quad::<CMP, VRS>(self, tri, src, qx, qy, flags);
                qx += 2;
            }
            qy += 2;
        }
    }

    /// Depth-only fast rasterizer: SIMD early-Z test, direct depth tile writes, and Hi-Z
    /// block coverage tracking with no `fs_in` interpolation or fragment shading.
    #[inline(never)]
    pub(super) fn tile_tri_depth_only<const LEQUAL: bool>(
        &mut self,
        tri: &PreparedTri,
        tile: Rect,
    ) {
        let (x0, y0, x1, y1) = tri_bounds(tri, tile);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        // A triangle spanning the whole 32x32 tile skips every edge test and bounds mask.
        let full_tile = tile.w == TILE_SIZE
            && tile.h == TILE_SIZE
            && tri.min[0] <= tile.x
            && tri.min[1] <= tile.y
            && tri.max[0] >= tile.x + TILE_SIZE
            && tri.max[1] >= tile.y + TILE_SIZE
            && tri_covers_tile(
                tri,
                tile,
                self.ctx.clip,
                self.target.width as i32,
                self.target.height as i32,
            );
        if full_tile {
            let finite = tri_depth_finite(tri, self.zless.bias);
            if finite {
                self.depth_only_covered::<LEQUAL>(tri);
                self.tighten_hiz(tri);
                return;
            }
        }
        let covered = (x1 - x0) >= 4 && (y1 - y0) >= 4 && box_interior(tri, x0, y0, x1, y1);
        if covered {
            self.depth_only_span::<LEQUAL, true>(tri, x0, y0, x1, y1);
        } else {
            self.depth_only_span::<LEQUAL, false>(tri, x0, y0, x1, y1);
        }
        self.tighten_hiz(tri);
    }

    /// Full-tile depth-only walk: every pixel of the 32x32 tile is covered, so no edge or
    /// bounds tests run. Each 4x1 strip loads and stores one contiguous depth row; per-pixel
    /// coordinates use the absolute even quad-grid parity so depth stays bit-identical.
    #[inline(never)]
    pub(super) fn depth_only_covered<const LEQUAL: bool>(&mut self, tri: &PreparedTri) {
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        if skip_blocks == 0xFFFF {
            #[cfg(test)]
            if let Some(cache) = self.cache.as_mut() {
                cache.hiz_skips += (TILE_SIZE * TILE_SIZE / 4) as usize;
            }
            return;
        }
        debug_assert!(self.hiz_track, "depth-only walk requires Hi-Z tracking");
        let Raster {
            cache, hiz, zless, ..
        } = self;
        let Some(cache) = cache.as_deref_mut() else {
            return;
        };
        let HizState {
            written: hiz_written,
            tri_blocks: hiz_blocks,
            ..
        } = hiz;
        let ea0 = zless.ea[0];
        let ea2 = zless.ea[2];
        let inv_area = zless.inv_area;
        let zc = zless.zc;
        let bias = zless.bias;
        let zero = zless.zero;
        let one = zless.one;
        let mut dirty = 0u32;
        let mut tri_blocks = 0u16;
        let mut ly = 0i32;
        while ly < TILE_SIZE {
            let y = tile.y + ly;
            let yv = if y & 1 == 0 {
                y as f32 + 0.5
            } else {
                (y - 1) as f32 + 1.5
            };
            let ys = Lane4::splat_f32(yv);
            let ey0 = zless.eb[0].mul(ys).add(zless.ec[0]);
            let ey2 = zless.eb[2].mul(ys).add(zless.ec[2]);
            let row_base = (ly as usize) * TILE_STRIDE;
            let by_bits = (((ly as u32) >> 3) << 2) as usize & 0xC;
            let bit_row = ((ly & 7) as u32) * 8;
            let mut row_ok = false;
            let mut lx = 0i32;
            while lx < TILE_SIZE {
                let x = tile.x + lx;
                let b = (by_bits | (((lx >> 3) as usize) & 3)) & 15;
                if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
                    lx += 4;
                    continue;
                }
                let xs = if x & 1 == 0 {
                    let a = x as f32;
                    let c = (x + 2) as f32;
                    Lane4::from_f32s(a + 0.5, a + 1.5, c + 0.5, c + 1.5)
                } else {
                    let a = (x - 1) as f32;
                    let b = (x + 1) as f32;
                    let c = (x + 3) as f32;
                    Lane4::from_f32s(a + 1.5, b + 0.5, b + 1.5, c + 0.5)
                };
                let e0 = xs.mul(ea0).add(ey0);
                let e2 = xs.mul(ea2).add(ey2);
                let w2 = e0.mul(inv_area);
                let w1 = e2.mul(inv_area);
                let z = interp_depth_lane(&zc, w1, w2, bias);
                let zl = z.max(zero).min(one);
                let base = row_base + lx as usize;
                let cur = load_depth_row4(cache, base);
                let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                let mask = pass.bitmask();
                if mask == 0 {
                    lx += 4;
                    continue;
                }
                let out = if mask == 0xF {
                    zl
                } else {
                    Lane4::select(pass, zl, cur)
                };
                store_depth_row4(cache, base, out);
                row_ok = true;
                let bit = bit_row + ((lx & 7) as u32);
                hiz_written[b] |= (mask as u64) << bit;
                tri_blocks |= 1u16 << b;
                lx += 4;
            }
            if row_ok {
                dirty |= 1u32 << ((ly as u32) & (TILE_SIZE as u32 - 1));
            }
            ly += 1;
        }
        cache.dirty_depth |= dirty;
        *hiz_blocks |= tri_blocks;
    }

    /// One clipped box of the depth-only walk, with the same 8x8 Hi-Z block skips as
    /// the early-Z opaque walk. The quad body is inlined so the cache depth slice, row
    /// bits, and Hi-Z coverage stay in locals across the whole row.
    #[inline(never)]
    pub(super) fn depth_only_span<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let tile = *self.tile;
        let (tile_x, tile_y) = (tile.x, tile.y);
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        let bx0 = ((x0 - tile_x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile_x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let ea = self.zless.ea;
        let inv_area = self.zless.inv_area;
        let zc = self.zless.zc;
        let bias = self.zless.bias;
        let zero = self.zless.zero;
        let one = self.zless.one;
        let two = self.zless.two;
        let edges = tri.edges();
        let finite_depth = tri.z.iter().all(|z| z.is_finite())
            && bias.is_finite()
            && tri.inv_area.is_finite()
            && edges
                .iter()
                .all(|e| e.a.is_finite() && e.b.is_finite() && e.c.is_finite());
        debug_assert!(self.hiz_track, "depth-only walk requires Hi-Z tracking");
        let Some(cache) = self.cache.as_deref_mut() else {
            return;
        };
        let mut dirty = 0u32;
        let mut tri_blocks = 0u16;
        #[cfg(test)]
        let mut hiz_skips = 0usize;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile_y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            let ey = [
                self.zless.eb[0].mul(ys).add(self.zless.ec[0]),
                self.zless.eb[1].mul(ys).add(self.zless.ec[1]),
                self.zless.eb[2].mul(ys).add(self.zless.ec[2]),
            ];
            let row_interior = qy >= y0 && qy + 1 < y1;
            let row_bits = 1u32 << ((ly as u32) & (TILE_SIZE as u32 - 1));
            let next_row_bits = 1u32 << (((ly + 1) as u32) & (TILE_SIZE as u32 - 1));
            let row_base = (ly as usize).wrapping_mul(TILE_STRIDE);
            let mut qx = x_start;
            let mut xs = quad_xs(x_start, &self.zless);
            while qx < x1 {
                let lx = qx - tile_x;
                if skip_blocks != 0
                    && (lx & 7) != 7
                    && (ly & 7) != 7
                    && skip_blocks & (1 << ((((ly >> 3) << 2) | (lx >> 3)) as usize & 15)) != 0
                {
                    #[cfg(test)]
                    {
                        hiz_skips += 1;
                    }
                    qx += 2;
                    xs = xs.add(two);
                    continue;
                }
                let (cov_bits, e0, e2, interior) = if COVERED {
                    let interior = row_interior && qx >= x_int0 && qx < x_int1;
                    let mut cov = 0xF;
                    if !interior {
                        if qx < bx0 {
                            cov &= !0b0101;
                        }
                        if qx + 1 >= bx1 {
                            cov &= !0b1010;
                        }
                        if qy < by0 {
                            cov &= !0b0011;
                        }
                        if qy + 1 >= by1 {
                            cov &= !0b1100;
                        }
                    }
                    if cov == 0 {
                        qx += 2;
                        xs = xs.add(two);
                        continue;
                    }
                    let e0 = xs.mul(ea[0]).add(ey[0]);
                    let e2 = xs.mul(ea[2]).add(ey[2]);
                    (cov, e0, e2, interior)
                } else {
                    let eth = self.zless.eth;
                    let e0 = xs.mul(ea[0]).add(ey[0]);
                    let e1 = xs.mul(ea[1]).add(ey[1]);
                    let e2 = xs.mul(ea[2]).add(ey[2]);
                    let mut cov = e0
                        .ge(eth[0])
                        .and(e1.ge(eth[1]))
                        .and(e2.ge(eth[2]))
                        .bitmask();
                    if cov == 0 {
                        qx += 2;
                        xs = xs.add(two);
                        continue;
                    }
                    let interior = row_interior && qx >= x_int0 && qx < x_int1;
                    if !interior {
                        if qx < bx0 {
                            cov &= !0b0101;
                        }
                        if qx + 1 >= bx1 {
                            cov &= !0b1010;
                        }
                        if qy < by0 {
                            cov &= !0b0011;
                        }
                        if qy + 1 >= by1 {
                            cov &= !0b1100;
                        }
                    }
                    if cov == 0 {
                        qx += 2;
                        xs = xs.add(two);
                        continue;
                    }
                    (cov, e0, e2, interior)
                };
                let w2 = e0.mul(inv_area);
                let w1 = e2.mul(inv_area);
                let z = interp_depth_lane(&zc, w1, w2, bias);
                let zl = if finite_depth {
                    z.max(zero).min(one)
                } else {
                    sanitize_depth_lane(z)
                };
                let cur = cached_depth_quad(cache, ly, row_base, lx, interior);
                let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
                let ok_bits = cov_bits & pass.bitmask();
                if ok_bits == 0 {
                    qx += 2;
                    xs = xs.add(two);
                    continue;
                }
                let base = row_base.wrapping_add(lx as usize) & TILE_MASK;
                let at1 = (base + 1) & TILE_MASK;
                let at2 = (base + TILE_STRIDE) & TILE_MASK;
                let at3 = (at2 + 1) & TILE_MASK;
                let zs = zl.to_f32s();
                if ok_bits == 0xF {
                    cache.depth[base] = zs[0];
                    cache.depth[at1] = zs[1];
                    cache.depth[at2] = zs[2];
                    cache.depth[at3] = zs[3];
                    dirty |= row_bits | next_row_bits;
                } else {
                    if ok_bits & 1 != 0 {
                        cache.depth[base] = zs[0];
                    }
                    if ok_bits & 2 != 0 {
                        cache.depth[at1] = zs[1];
                    }
                    if ok_bits & 4 != 0 {
                        cache.depth[at2] = zs[2];
                    }
                    if ok_bits & 8 != 0 {
                        cache.depth[at3] = zs[3];
                    }
                    if ok_bits & 0b0011 != 0 {
                        dirty |= row_bits;
                    }
                    if ok_bits & 0b1100 != 0 {
                        dirty |= next_row_bits;
                    }
                }
                let cx = lx & 7;
                let cy = ly & 7;
                if (lx | ly) >= 0 && cx < 7 && cy < 7 {
                    let bit = (cy * 8 + cx) as u32;
                    let q4 = ((ok_bits & 0b0011) | ((ok_bits & 0b1100) << 6)) as u64;
                    let b = ((((ly >> 3) << 2) | (lx >> 3)) as usize) & 15;
                    self.hiz.written[b] |= q4 << bit;
                    tri_blocks |= 1u16 << b;
                }
                qx += 2;
                xs = xs.add(two);
            }
            qy += 2;
        }
        cache.dirty_depth |= dirty;
        self.hiz.tri_blocks |= tri_blocks;
        #[cfg(test)]
        if hiz_skips != 0 {
            cache.hiz_skips += hiz_skips;
        }
    }

    #[inline(never)]
    pub(super) fn tile_tri_generic(&mut self, tri: &PreparedTri, tile: Rect) {
        self.begin_tri();
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ctx = self.ctx;
        let needs_z = self.needs_z;
        let skip_weights = self.quad_skip_weights;
        let vrs = self.vrs;
        let pending_planes = ctx.uses_discard
            || (ctx.needs_depth && ctx.state.depth.write_mask)
            || (ctx.state.stencil.enabled && ctx.has_stencil && stencil_ops_write(ctx.state));
        let mut flags = 0u32;
        if self.quad_path_a {
            flags |= QUAD_PATH_A;
        }
        if self.quad_generic {
            flags |= QUAD_GENERIC;
        }
        if needs_z {
            flags |= QUAD_NEEDS_Z;
        }
        if skip_weights {
            flags |= QUAD_SKIP_WEIGHTS;
        }
        if ctx.uses_discard {
            flags |= QUAD_USES_DISCARD;
        }
        if ctx.has_pixel_test {
            flags |= QUAD_HAS_PIXEL_TEST;
        }
        if vrs {
            flags |= QUAD_VRS;
        }
        if pending_planes {
            flags |= QUAD_PENDING_PLANES;
        }
        let edges = tri.edges();
        self.zless.ea = [
            Lane4::splat_f32(edges[0].a),
            Lane4::splat_f32(edges[1].a),
            Lane4::splat_f32(edges[2].a),
        ];
        self.zless.eb = [
            Lane4::splat_f32(edges[0].b),
            Lane4::splat_f32(edges[1].b),
            Lane4::splat_f32(edges[2].b),
        ];
        self.zless.ec = [
            Lane4::splat_f32(edges[0].c),
            Lane4::splat_f32(edges[1].c),
            Lane4::splat_f32(edges[2].c),
        ];
        self.zless.eth = edge_thresholds(&edges);
        if needs_z {
            self.zless.zc = tri_lane(tri.z);
        }
        let const_inv_inv_w = tri_const_inv_inv_w(tri.inv_w);
        self.zless.const_inv_inv_w = const_inv_inv_w;
        if const_inv_inv_w.is_some() {
            self.zless.inv_w = Lane4::splat_f32(tri.inv_w[0]);
        } else {
            self.zless.iwc = tri_lane(tri.inv_w);
        }
        if !skip_weights {
            self.zless.inv_area = Lane4::splat_f32(tri.inv_area);
        }
        self.zless.x0 = x0;
        self.zless.y0 = y0;
        self.zless.x1 = x1;
        self.zless.y1 = y1;
        // Sample points are half-integers, so stepping `xs` by 2.0 from the row origin is exact.
        let stride = ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let ea = self.zless.ea;
        let eth = self.zless.eth;
        let eb = self.zless.eb;
        let ec = self.zless.ec;
        let inv_area = self.zless.inv_area;
        let zc = self.zless.zc;
        let bias = tri.depth_bias;
        let two = self.zless.two;
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ys = Lane4::from_f32s(
                qy as f32 + 0.5,
                qy as f32 + 0.5,
                qy as f32 + 1.5,
                qy as f32 + 1.5,
            );
            let ey = [
                eb[0].mul(ys).add(ec[0]),
                eb[1].mul(ys).add(ec[1]),
                eb[2].mul(ys).add(ec[2]),
            ];
            let row_interior = qy >= y0 && qy + 1 < y1;
            let mut qx = x_start;
            let mut xs = Lane4::from_f32s(
                x_start as f32 + 0.5,
                x_start as f32 + 1.5,
                x_start as f32 + 0.5,
                x_start as f32 + 1.5,
            );
            while qx < x1 {
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                self.quad(
                    ctx, tri, qx, qy, xs, src, interior, flags, ea, eth, ey, inv_area, zc, bias,
                );
                xs = xs.add(two);
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quad(
        &mut self,
        ctx: &DrawCtx<'_>,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        xs: Lane4,
        src: &[f32],
        interior: bool,
        flags: u32,
        ea: [Lane4; 3],
        eth: [Lane4; 3],
        ey: [Lane4; 3],
        inv_area: Lane4,
        zc: Triple,
        bias: f32,
    ) {
        let e0 = xs.mul(ea[0]).add(ey[0]);
        let e1 = xs.mul(ea[1]).add(ey[1]);
        let e2 = xs.mul(ea[2]).add(ey[2]);
        let c0 = e0.ge(eth[0]);
        let c1 = e1.ge(eth[1]);
        let c2 = e2.ge(eth[2]);
        let cov = c0.and(c1).and(c2);
        let mut cov_bits = cov.bitmask();
        if cov_bits == 0 {
            return;
        }
        if !interior {
            // Only quads straddling the triangle bounds need the per-edge lane mask.
            let (bx0, by0, bx1, by1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
            if qx < bx0 || qx + 1 >= bx1 || qy < by0 || qy + 1 >= by1 {
                if qx < bx0 {
                    cov_bits &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_bits &= !0b1010;
                }
                if qy < by0 {
                    cov_bits &= !0b0011;
                }
                if qy + 1 >= by1 {
                    cov_bits &= !0b1100;
                }
            }
            if cov_bits == 0 {
                return;
            }
        }
        let (w1, w2, z) = if flags & QUAD_SKIP_WEIGHTS != 0 {
            (Lane4::zero(), Lane4::zero(), Lane4::zero())
        } else {
            // `e[i]` is the edge opposite vertex `i + 2`, so rotate to per-vertex weights.
            let w1 = e2.mul(inv_area);
            let w2 = e0.mul(inv_area);
            let z = if flags & QUAD_NEEDS_Z != 0 {
                interp_depth_lane(&zc, w1, w2, bias)
            } else {
                Lane4::zero()
            };
            (w1, w2, z)
        };
        // Flush before testing so a queued triangle's deferred writes land first.
        let vrs = flags & QUAD_VRS != 0;
        let queued = if vrs {
            self.batch.vrs_quads
        } else {
            self.batch.quads
        };
        let full = if vrs {
            queued == VRS_QUADS
        } else {
            queued == QUADS_PER_BATCH
        };
        if flags & QUAD_GENERIC != 0
            && (full
                || (queued > 0
                    && (tri.front_facing != self.batch.front
                        || (flags & QUAD_PENDING_PLANES != 0
                            && self.batch.multi_tri
                            && self.pending_has_quad(qx, qy)))))
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let mut ok_bits = 0u32;
        if flags & QUAD_USES_DISCARD == 0 {
            if flags & QUAD_HAS_PIXEL_TEST != 0 {
                let front = tri.front_facing;
                let stencil_on = ctx.state.stencil.enabled && ctx.has_stencil;
                let depth_on = ctx.needs_depth;
                let face = *stencil_face(ctx.state, front);
                let tile = *self.tile;
                let base = ((qy - tile.y) * TILE_SIZE + (qx - tile.x)) as usize & TILE_MASK;
                let at = [
                    base,
                    (base + 1) & TILE_MASK,
                    (base + TILE_STRIDE) & TILE_MASK,
                    (base + TILE_STRIDE + 1) & TILE_MASK,
                ];
                let zs = if depth_on {
                    sanitize_depth_lane(z).to_f32s()
                } else {
                    [0.0; 4]
                };
                if let Some(cache) = self.cache.as_mut() {
                    let fail_writes =
                        stencil_on && face.fail != StencilOp::Keep && face.write_mask != 0;
                    let zfail_writes =
                        stencil_on && face.zfail != StencilOp::Keep && face.write_mask != 0;
                    for i in 0..4 {
                        if cov_bits & (1 << i) == 0 {
                            continue;
                        }
                        let idx = at[i];
                        let mut pass = true;
                        if stencil_on {
                            let cur = cache.stencil[idx];
                            if !stencil_test(&face, cur) {
                                if fail_writes {
                                    cache.stencil[idx] = stencil_write(
                                        cur,
                                        face.fail.apply(cur, face.ref_val),
                                        face.write_mask,
                                    );
                                    cache.mark_stencil(idx);
                                }
                                pass = false;
                            }
                        }
                        if pass
                            && depth_on
                            && !ctx.state.depth.func.test_f32(zs[i], cache.depth[idx])
                        {
                            if zfail_writes {
                                let cur = cache.stencil[idx];
                                cache.stencil[idx] = stencil_write(
                                    cur,
                                    face.zfail.apply(cur, face.ref_val),
                                    face.write_mask,
                                );
                                cache.mark_stencil(idx);
                            }
                            pass = false;
                        }
                        if pass {
                            ok_bits |= 1 << i;
                        }
                    }
                } else {
                    let px = [qx, qx + 1, qx, qx + 1];
                    let py = [qy, qy, qy + 1, qy + 1];
                    let width = self.target.width as usize;
                    for i in 0..4 {
                        if cov_bits & (1 << i) == 0 {
                            continue;
                        }
                        let depth = sanitize_depth(zs[i]);
                        let idx = py[i] as usize * width + px[i] as usize;
                        if test_pixel(ctx.state, self.target, idx, depth, front) {
                            ok_bits |= 1 << i;
                        }
                    }
                }
                if ok_bits == 0 {
                    return;
                }
            } else {
                // With no depth or stencil test every covered lane trivially passes.
                ok_bits = cov_bits;
            }
        }
        if flags & QUAD_PATH_A != 0 {
            let zs = z.to_f32s();
            let px = [qx, qx + 1, qx, qx + 1];
            let py = [qy, qy, qy + 1, qy + 1];
            for i in 0..4 {
                if ok_bits & (1 << i) == 0 {
                    continue;
                }
                let depth = sanitize_depth(zs[i]);
                self.commit_px_color(px[i], py[i], depth, tri.front_facing, 0.0, 0.0, 0.0, 0.0, 0);
            }
            return;
        }
        if let Some(trivial) = ctx.fast_color {
            if self.native_kernel.is_none() {
                let zs = z.to_f32s();
                let px = [qx, qx + 1, qx, qx + 1];
                let py = [qy, qy, qy + 1, qy + 1];
                let iwc = tri_lane(tri.inv_w);
                self.fast_quad(tri, trivial, px, py, w1, w2, &iwc, &zs, ok_bits);
                return;
            }
        }
        if vrs {
            self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        } else {
            self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        }
    }

    /// Queues one generic (VM-shaded) quad into the current fine 16-lane fragment batch.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_fine_quad(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        src: &[f32],
    ) {
        if self.batch.quads == 0 {
            self.batch.front = tri.front_facing;
        }
        let rows = quad_row_mask(qy, self.tile.y, ok_bits);
        self.queue_fine_quad_inline(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, rows, src);
    }

    /// Inline form of `queue_fine_quad` for walks that call it every passing quad, so the
    /// batch slot fill runs in the caller and only a full batch pays the flush call. The
    /// caller has already set `batch.front` and precomputed the dirty row mask `rows`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_fine_quad_inline(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        rows: u32,
        src: &[f32],
    ) {
        let q = self.batch.quads;
        debug_assert_eq!(
            self.batch.vrs_quads, 0,
            "a per-quad batch must not hold VRS slots"
        );
        // `quads` is always below `QUADS_PER_BATCH` here, so the mask keeps the index in range.
        let ql = q & QUAD_MASK;
        if !self.queue_quad_slot(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, ql, rows, src) {
            return;
        }
        if self.hiz_track && ok_bits != 0 {
            self.note_hiz_written(qx, qy, ok_bits);
        }
        let next = q + 1;
        self.batch.quads = next;
        if next == QUADS_PER_BATCH {
            self.flush();
        }
    }

    /// Records the pixels of the quad at `(qx, qy)` that `ok_bits` says this triangle wrote.
    #[inline(always)]
    pub(super) fn note_hiz_written(&mut self, qx: i32, qy: i32, ok_bits: u32) {
        let lx = qx - self.tile.x;
        let ly = qy - self.tile.y;
        let (cx, cy) = (lx & 7, ly & 7);
        // A quad on a block boundary writes into two blocks, so leave both bounds alone.
        if (lx | ly) < 0 || cx >= 7 || cy >= 7 {
            return;
        }
        let bit = (cy * 8 + cx) as u32;
        let q4 = ((ok_bits & 0b0011) | ((ok_bits & 0b1100) << 6)) as u64;
        let quad = q4 << bit;
        let b = ((((ly >> 3) << 2) | (lx >> 3)) as usize) & 15;
        self.hiz.written[b] |= quad;
        self.hiz.tri_blocks |= 1 << b;
    }

    /// Records every pixel of an axis-aligned rectangle the triangle fully covered.
    #[inline(always)]
    pub(super) fn note_hiz_rect(
        written: &mut [u64; 16],
        tri_blocks: &mut u16,
        tile: Rect,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let lx0 = (x0 - tile.x).clamp(0, TILE_SIZE);
        let lx1 = (x1 - tile.x).clamp(0, TILE_SIZE);
        let ly0 = (y0 - tile.y).clamp(0, TILE_SIZE);
        let ly1 = (y1 - tile.y).clamp(0, TILE_SIZE);
        if lx0 >= lx1 || ly0 >= ly1 {
            return;
        }
        for by in (ly0 >> 3)..=((ly1 - 1) >> 3) {
            let r0 = ly0.max(by << 3) - (by << 3);
            let r1 = ly1.min((by << 3) + 8) - (by << 3);
            for bx in (lx0 >> 3)..=((lx1 - 1) >> 3) {
                let c0 = lx0.max(bx << 3) - (bx << 3);
                let c1 = lx1.min((bx << 3) + 8) - (bx << 3);
                if c0 >= c1 || r0 >= r1 {
                    continue;
                }
                let width = c1 - c0;
                let row_bits = if width == 8 {
                    0xFFu64
                } else {
                    ((1u64 << width) - 1) << c0
                };
                let mut mask = 0u64;
                for r in r0..r1 {
                    mask |= row_bits << (r * 8);
                }
                let b = ((by << 2) | bx) as usize & 15;
                written[b] |= mask;
                *tri_blocks |= 1u16 << b;
            }
        }
    }

    /// Quads queued in the current batch, whichever packing is active.
    #[inline(always)]
    pub(super) fn pending_len(&self) -> usize {
        if self.vrs {
            self.batch.vrs_quads
        } else {
            self.batch.quads
        }
    }

    /// True when a queued quad already starts at `(qx, qy)`, so a same-quad write must flush.
    #[inline(always)]
    pub(super) fn pending_has_quad(&self, qx: i32, qy: i32) -> bool {
        if self.vrs {
            self.batch.vrs_has_quad(qx, qy)
        } else {
            self.batch.has_quad(qx, qy)
        }
    }

    /// Writes one quad into batch slot `ql`; the caller owns the batch count and flush.
    /// A constant per-vertex reciprocal `w` skips the per-quad sum and divide exactly.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_quad_slot(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        ql: usize,
        rows: u32,
        src: &[f32],
    ) -> bool {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        if self.batch.fs_in.len() < stride {
            return false;
        }
        let Some(src) = src.get(..stride * 3) else {
            return false;
        };
        let builtin_mask = ctx.builtin_mask;
        // The arena stores `(v0, (v1-v0)*iw1, (v2-v0)*iw2)`, so `v0` is the only base term.
        let (inv_w, pw1, pw2) = if !self.need_inv_w {
            let zero = Lane4::zero();
            (zero, w1.mul(zero), w2.mul(zero))
        } else {
            match self.zless.const_inv_inv_w {
                Some(inv_inv_w) => {
                    if tri.inv_w[0] == 1.0 {
                        (self.zless.inv_w, w1, w2)
                    } else {
                        (self.zless.inv_w, w1.mul(inv_inv_w), w2.mul(inv_inv_w))
                    }
                }
                None => {
                    let iwc = &self.zless.iwc;
                    let mut inv_w = iwc[0].add(w1.mul(iwc[1])).add(w2.mul(iwc[2]));
                    if inv_w.le(Lane4::zero()).mask_any() {
                        inv_w = inv_w.max(self.zless.min_pos);
                    }
                    // One reciprocal replaces `stride` divides; `mul` beats `div` on x86 and ARM64.
                    let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w);
                    (inv_w, w1.mul(inv_inv_w), w2.mul(inv_inv_w))
                }
            }
        };
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = z;
        if builtin_mask & FRAG_COORD_W_MASK != 0 {
            self.batch.inv_w[ql] = inv_w;
        }
        if builtin_mask & FRAG_COORD_XY_MASK != 0 {
            let h = ctx.height;
            self.batch.frag_x[ql] = Lane4::from_f32s(
                qx as f32 + 0.5,
                qx as f32 + 1.5,
                qx as f32 + 0.5,
                qx as f32 + 1.5,
            );
            self.batch.frag_y[ql] = Lane4::from_f32s(
                h - (qy as f32 + 0.5),
                h - (qy as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
                h - ((qy + 1) as f32 + 0.5),
            );
        }
        for (out, v) in self.batch.fs_in.iter_mut().zip(src.chunks_exact(3)) {
            let [a, d1, d2] = v else { continue };
            let (s0, s1) = splat_pair(*a, *d1);
            out.0[ql] = s0.add(s1.mul(pw1)).add(Lane4::splat_f32(*d2).mul(pw2));
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quad_keys[ql] = quad_key(qx, qy);
        self.batch.rows |= rows;
        true
    }

    /// Fills one batch slot from varying records the caller already split, so the
    /// full-tile strip loop pays no per-quad slice checks. Reads the per-triangle inverse-w
    /// constants from `self.zless` so the caller keeps no vector across the strip loop.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_quad_slot_pre(
        &mut self,
        qx: i32,
        qy: i32,
        cov_bits: u32,
        ok_bits: u32,
        w1: Lane4,
        w2: Lane4,
        z: Lane4,
        ql: usize,
        src: &[f32],
    ) {
        let ctx = self.ctx;
        let stride = ctx.vary_stride;
        let need_inv_w = self.need_inv_w;
        let (inv_w, inv_inv_w) = if !need_inv_w {
            let zero = Lane4::zero();
            (zero, zero)
        } else {
            match self.zless.const_inv_inv_w {
                Some(inv_inv_w) => (self.zless.inv_w, inv_inv_w),
                None => {
                    let mut inv_w = self.zless.iwc[0]
                        .add(w1.mul(self.zless.iwc[1]))
                        .add(w2.mul(self.zless.iwc[2]));
                    if inv_w.le(Lane4::zero()).mask_any() {
                        inv_w = inv_w.max(self.zless.min_pos);
                    }
                    (inv_w, Lane4::splat_f32(1.0).div(inv_w))
                }
            }
        };
        let pw1 = w1.mul(inv_inv_w);
        let pw2 = w2.mul(inv_inv_w);
        let lane0 = ql * 4;
        self.batch.qx[ql] = qx;
        self.batch.qy[ql] = qy;
        self.batch.depth[ql] = z;
        if ctx.builtin_mask & FRAG_COORD_W_MASK != 0 {
            self.batch.inv_w[ql] = inv_w;
        }
        let Some(src) = src.get(..stride * 3) else {
            return;
        };
        for (out, v) in self.batch.fs_in.iter_mut().zip(src.chunks_exact(3)) {
            let [a, d1, d2] = v else { continue };
            let (s0, s1) = splat_pair(*a, *d1);
            out.0[ql] = s0.add(s1.mul(pw1)).add(Lane4::splat_f32(*d2).mul(pw2));
        }

        if ctx.builtin_mask & FRAG_COORD_XY_MASK != 0 {
            self.fill_frag_coords(qx, qy, ql);
        }
        self.batch.cov |= cov_bits << lane0;
        self.batch.early_ok |= ok_bits << lane0;
        self.batch.quad_keys[ql] = quad_key(qx, qy);
        self.batch.rows |= quad_row_mask(qy, self.tile.y, ok_bits);
    }

    /// Fills the `gl_FragCoord.xy` batch slots for one quad. Outlined so the strip keeps
    /// no coordinate constants live across its varying loops.
    #[inline(never)]
    pub(super) fn fill_frag_coords(&mut self, qx: i32, qy: i32, ql: usize) {
        let mask = self.ctx.builtin_mask;
        if mask & (1 << builtin_id::FRAG_COORD_X) != 0 {
            let xs = quad_xs(qx, &self.zless);
            self.batch.frag_x[ql] = xs;
        }
        if mask & (1 << builtin_id::FRAG_COORD_Y) != 0 {
            let h = self.ctx.height;
            let ys = quad_ys(qy, &self.zless);
            self.batch.frag_y[ql] = Lane4::splat_f32(h).sub(ys);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{DepthState, StencilFace, StencilState};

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
void main() { gl_FragColor = vec4(v_color.rgb, 1.0); }
"#;

    fn program() -> CompiledProgram {
        compile_and_link(VS, FS, GlApi::WebGl1, &[]).expect("program links")
    }

    fn target(w: u32, h: u32) -> RenderTarget {
        RenderTarget::new(w, h, true, true).expect("render target")
    }

    fn state(w: u32, h: u32) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        }
    }

    fn varying(x: f32, y: f32, z: f32, w: f32, slots: &[f32]) -> ClipVertex {
        let mut v = ClipVertex {
            clip: [x, y, z, w],
            point_size: 1.0,
            varyings: [0.0; MAX_VARYING_SLOTS],
        };
        v.varyings[..slots.len()].copy_from_slice(slots);
        v
    }

    fn pixel(t: &RenderTarget, x: usize, y: usize) -> [u8; 4] {
        let bytes = t.primary_rgba8().expect("rgba8 attachment");
        let base = (y * t.width as usize + x) * 4;
        [
            bytes[base],
            bytes[base + 1],
            bytes[base + 2],
            bytes[base + 3],
        ]
    }

    fn assert_identical(a: &RenderTarget, b: &RenderTarget) {
        assert_eq!(a.width, b.width);
        assert_eq!(a.height, b.height);
        assert_eq!(a.primary_rgba8(), b.primary_rgba8());
        assert_eq!(a.depth.as_deref(), b.depth.as_deref());
        assert_eq!(a.stencil.as_deref(), b.stencil.as_deref());
    }

    fn generic_state(mut st: DrawState) -> DrawState {
        st.stencil = StencilState {
            enabled: true,
            front: StencilFace::default(),
            back: StencilFace::default(),
        };
        st
    }

    #[allow(clippy::too_many_arguments)]
    fn rect_quad(
        w: f32,
        h: f32,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        z: f32,
        color: [f32; 4],
    ) -> [ClipVertex; 6] {
        let cx = |x: i32| (x as f32 / w) * 2.0 - 1.0;
        let cy = |y: i32| 1.0 - (y as f32 / h) * 2.0;
        let a = varying(cx(x0), cy(y0), z, 1.0, &color);
        let b = varying(cx(x1), cy(y0), z, 1.0, &color);
        let c = varying(cx(x1), cy(y1), z, 1.0, &color);
        let d = varying(cx(x0), cy(y1), z, 1.0, &color);
        [a, b, c, a, c, d]
    }

    #[test]
    fn equal_hiz_blocks_skip_and_match_without_persistent_bound() {
        let prog = program();
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "shader must take the VM path"
        );
        let (w, h) = (32u32, 32u32);
        let depth_st = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let left = rect_quad(w as f32, h as f32, 0, 0, 16, 32, -0.4, [0.0; 4]);
        let right = rect_quad(w as f32, h as f32, 16, 0, 32, 32, 0.0, [0.0; 4]);
        let red = rect_quad(w as f32, h as f32, 0, 0, 32, 32, 0.0, [1.0, 0.0, 0.0, 1.0]);
        let green = rect_quad(w as f32, h as f32, 8, 8, 24, 24, 0.0, [0.0, 1.0, 0.0, 1.0]);
        let mut verts = Vec::new();
        verts.extend_from_slice(&red);
        verts.extend_from_slice(&green);
        let equal_st = DrawState {
            depth: DepthState {
                test_enabled: true,
                write_mask: false,
                func: CompareFunc::Equal,
                ..DepthState::default()
            },
            ..state(w, h)
        };
        let run =
            |persistent: bool, drop_hiz: bool, st: &DrawState| -> (RenderTarget, usize, usize) {
                let mut t = target(w, h);
                t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
                let mut raster = Rasterizer::new();
                raster.set_persistent_hiz(persistent);
                let mut vm = ShaderVm::new();
                let mut prepass = state(w, h);
                prepass.depth = depth_st;
                prepass.color_mask = [false; 4];
                for quad in [&left, &right] {
                    raster.draw_primitives(
                        PrimitiveMode::Triangles,
                        quad,
                        &prog,
                        &[],
                        &NullSampler,
                        &prepass,
                        &mut t,
                        &mut vm,
                    );
                }
                if drop_hiz {
                    t.invalidate_hiz();
                }
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    st,
                    &mut t,
                    &mut vm,
                );
                (t, raster.cache.hiz_skips, raster.read_only_zless_quads)
            };
        let (fast, skips, quads) = run(true, false, &equal_st);
        assert!(quads > 0, "EQUAL draw must take the read-only early-Z path");
        assert!(skips > 0, "occluded 8x8 blocks must be skipped");
        let (reference, _, _) = run(false, false, &equal_st);
        assert_identical(&fast, &reference);
        let (fallback, fallback_skips, _) = run(true, true, &equal_st);
        assert!(
            fallback_skips > 0,
            "fallback depth scan must still skip blocks"
        );
        assert_identical(&fast, &fallback);
        let (generic, _, _) = run(true, false, &generic_state(equal_st));
        assert_identical(&fast, &generic);
        assert_eq!(pixel(&fast, 4, 4), [0, 0, 0, 0]);
        assert_eq!(pixel(&fast, 20, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&fast, 20, 20), [0, 255, 0, 255]);
        assert_eq!(pixel(&fast, 12, 20), [0, 0, 0, 0]);
    }

    #[test]
    fn greater_and_gequal_never_skip_lower_depth_blocks() {
        let prog = program();
        let (w, h) = (32u32, 32u32);
        let red = rect_quad(w as f32, h as f32, 0, 0, 32, 32, 0.0, [1.0, 0.0, 0.0, 1.0]);
        let green = rect_quad(w as f32, h as f32, 8, 8, 24, 24, 0.0, [0.0, 1.0, 0.0, 1.0]);
        let mut verts = Vec::new();
        verts.extend_from_slice(&red);
        verts.extend_from_slice(&green);
        for func in [CompareFunc::Greater, CompareFunc::Gequal] {
            let st = DrawState {
                depth: DepthState {
                    test_enabled: true,
                    write_mask: false,
                    func,
                    ..DepthState::default()
                },
                ..state(w, h)
            };
            let run = |st: &DrawState| -> (RenderTarget, usize, usize) {
                let mut t = target(w, h);
                t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
                t.clear_depth(0.0, true, None);
                let mut raster = Rasterizer::new();
                let mut vm = ShaderVm::new();
                raster.draw_primitives(
                    PrimitiveMode::Triangles,
                    &verts,
                    &prog,
                    &[],
                    &NullSampler,
                    st,
                    &mut t,
                    &mut vm,
                );
                (t, raster.cache.hiz_skips, raster.read_only_zless_quads)
            };
            let (fast, skips, quads) = run(&st);
            assert!(quads > 0, "{func:?} must take the read-only early-Z path");
            assert_eq!(skips, 0, "{func:?} must not reject lower-depth blocks");
            assert_eq!(pixel(&fast, 4, 4), [255, 0, 0, 255]);
            assert_eq!(pixel(&fast, 20, 20), [0, 255, 0, 255]);
            let (generic, _, _) = run(&generic_state(st));
            assert_identical(&fast, &generic);
        }
    }

    fn expected_pw(inv_w: [f32; 3], w1: Lane4, w2: Lane4) -> (Lane4, Lane4, Lane4) {
        let mut inv_w_lane = Lane4::splat_f32(inv_w[0]);
        let (pw1, pw2) = match tri_const_inv_inv_w(inv_w) {
            Some(inv) => {
                if inv_w[0] == 1.0 {
                    (w1, w2)
                } else {
                    (w1.mul(inv), w2.mul(inv))
                }
            }
            None => {
                let iwc = tri_lane(inv_w);
                inv_w_lane = iwc[0].add(w1.mul(iwc[1])).add(w2.mul(iwc[2]));
                if inv_w_lane.le(Lane4::zero()).mask_any() {
                    inv_w_lane = inv_w_lane.max(Lane4::splat_f32(f32::MIN_POSITIVE));
                }
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w_lane);
                (w1.mul(inv_inv_w), w2.mul(inv_inv_w))
            }
        };
        (inv_w_lane, pw1, pw2)
    }

    #[test]
    fn queue_fine_quad_parity_for_affine_and_perspective_varyings() {
        let prog = program();
        let src = [0.25f32, -0.5, 0.75, 0.5, 1.25, -0.125];
        let w1 = Lane4::from_f32s(0.125, 0.25, 0.375, 0.5);
        let w2 = Lane4::from_f32s(-0.25, 0.5, -0.75, 1.0);
        let z = Lane4::from_f32s(0.25, 0.5, 0.75, 1.0);
        for inv_w in [[1.0, 1.0, 1.0], [2.0, 2.0, 2.0], [1.0, 2.0, 4.0]] {
            let mut batch = Box::new(Batch::default());
            batch.reset(2);
            let mut t = RenderTarget::new(8, 8, false, false).expect("render target");
            let mut vm = ShaderVm::new();
            let mut hiz = HizState::default();
            let mut consts = VrsConsts::default();
            let mut tile = Rect {
                x: 0,
                y: 0,
                w: 8,
                h: 8,
            };
            let st = DrawState {
                viewport: tile,
                ..DrawState::default()
            };
            let samplers = NullSampler;
            let mut ctx = Box::new(DrawCtx {
                program: &prog,
                fs_uniforms: &[],
                samplers: &samplers,
                state: &st,
                clip: tile,
                height: 8.0,
                vary_stride: 2,
                flat_mask: 0,
                uses_discard: false,
                fast_color: None,
                fast_rgba: None,
                fast_packed: None,
                color_outputs: 1,
                writes_color: true,
                has_depth: false,
                has_stencil: false,
                cache: CachePlan::default(),
                builtin_mask: FRAG_COORD_W_MASK,
                needs_depth: false,
                has_pixel_test: false,
                opaque_direct_color: false,
                color_is_rgba8: true,
                force_opaque_alpha: false,
                line_batching: false,
                frag_depth: false,
                vrs_2x2: false,
            });
            {
                let mut raster = Raster::new(
                    &mut ctx,
                    &[],
                    &[],
                    &mut batch,
                    &mut t,
                    None,
                    &mut vm,
                    None,
                    &mut hiz,
                    &mut consts,
                    &mut tile,
                );
                let tri = PreparedTri {
                    pos: [[0.0, 0.0], [8.0, 0.0], [0.0, 8.0]],
                    z: [0.5; 3],
                    inv_w,
                    inv_area: 0.25,
                    depth_bias: 0.0,
                    min: [0, 0],
                    max: [8, 8],
                    front_facing: true,
                    inv_inv_w: 0.0,
                    vary_base: 0,
                };
                zless_tri(&mut raster.zless, &tri, 0, 0, 8, 8);
                raster.queue_fine_quad(&tri, 2, 4, 0xF, 0x7, w1, w2, z, &src);
            }
            let (inv_w_lane, pw1, pw2) = expected_pw(inv_w, w1, w2);
            assert_eq!(
                batch.inv_w[0].to_bits(),
                inv_w_lane.to_bits(),
                "inv_w parity for {inv_w:?}"
            );
            assert_eq!(batch.depth[0].to_bits(), z.to_bits());
            assert_eq!((batch.qx[0], batch.qy[0]), (2, 4));
            assert_eq!(batch.cov, 0xF);
            assert_eq!(batch.early_ok, 0x7);
            assert_eq!(batch.quad_keys[0], quad_key(2, 4));
            assert_eq!(batch.rows, (1 << 4) | (1 << 5));
            let p1 = pw1.to_f32s();
            let p2 = pw2.to_f32s();
            for slot in 0..2 {
                let [a, d1, d2] = [src[slot * 3], src[slot * 3 + 1], src[slot * 3 + 2]];
                let got = batch.fs_in[slot].0[0].to_f32s();
                for lane in 0..4 {
                    let want = (a + d1 * p1[lane]) + d2 * p2[lane];
                    assert_eq!(
                        got[lane].to_bits(),
                        want.to_bits(),
                        "slot {slot} lane {lane} inv_w {inv_w:?}"
                    );
                }
            }
        }
    }

    fn one_one_blend() -> BlendState {
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        }
    }

    fn spot_program(fs: &str) -> CompiledProgram {
        compile_and_link(VS_SPOT, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    const VS_SPOT: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_SPOT: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    vec2 p = fract(gl_FragCoord.xy * 0.125) - 0.5;
    if (dot(p, p) > 0.16) discard;
    gl_FragColor = v_color;
}
"#;

    #[allow(clippy::too_many_arguments)]
    fn render_depth_blend(
        w: u32,
        h: u32,
        prepass_prog: &CompiledProgram,
        prepass: &[ClipVertex],
        prog: &CompiledProgram,
        verts: &[ClipVertex],
        st: &DrawState,
        force_vm: bool,
        untiled: bool,
    ) -> (RenderTarget, Rasterizer) {
        let mut t = target(w, h);
        t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
        t.clear_depth(1.0, true, None);
        let mut raster = Rasterizer::new();
        raster.set_force_vm(force_vm);
        raster.set_force_untiled(untiled);
        let mut vm = ShaderVm::new();
        let mut fill_st = state(w, h);
        fill_st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            prepass,
            prepass_prog,
            &[],
            &NullSampler,
            &fill_st,
            &mut t,
            &mut vm,
        );
        t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            st,
            &mut t,
            &mut vm,
        );
        (t, raster)
    }

    fn spotlight_prepass(w: u32, h: u32) -> Vec<ClipVertex> {
        let mut prepass = Vec::new();
        prepass.extend_from_slice(&rect_quad(
            w as f32,
            h as f32,
            0,
            0,
            32,
            48,
            0.2,
            [0.0, 0.0, 0.2, 1.0],
        ));
        prepass.extend_from_slice(&rect_quad(
            w as f32,
            h as f32,
            32,
            0,
            64,
            48,
            -0.6,
            [0.3, 0.0, 0.0, 1.0],
        ));
        prepass
    }

    fn spotlight_quads(w: u32, h: u32) -> Vec<ClipVertex> {
        let colors = [
            [0.7f32, 0.2, 0.1, 0.6],
            [0.3, 0.6, 0.2, 1.0],
            [0.1, 0.4, 0.8, 0.5],
            [0.9, 0.8, 0.1, 0.9],
            [0.2, 0.2, 0.2, 0.4],
            [0.5, 0.1, 0.7, 1.0],
            [0.4, 0.5, 0.6, 0.3],
            [0.8, 0.3, 0.2, 0.5],
        ];
        let rects = [
            (0, 0, 24, 24, -0.5),
            (16, 4, 56, 44, -0.9),
            (28, 8, 64, 48, -0.7),
            (24, 12, 48, 36, 0.2),
            (8, 20, 48, 48, 0.6),
            (36, 0, 64, 28, 0.9),
            (20, 16, 60, 40, -0.2),
            (4, 8, 40, 44, 0.4),
        ];
        let mut verts = Vec::new();
        for (i, &(x0, y0, x1, y1, z)) in rects.iter().enumerate() {
            verts.extend_from_slice(&rect_quad(w as f32, h as f32, x0, y0, x1, y1, z, colors[i]));
        }
        verts
    }

    #[test]
    fn deferred_spotlight_read_only_additive_discard_matches_untiled() {
        let prog = spot_program(FS_SPOT);
        assert!(prog.fs.reflection.uses_discard);
        assert!(prog.fs.reflection.builtin_mask & FRAG_COORD_MASK != 0);
        let fill = program();
        let (w, h) = (64u32, 48u32);
        let prepass = spotlight_prepass(w, h);
        let verts = spotlight_quads(w, h);
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: false,
            func: CompareFunc::Greater,
            ..DepthState::default()
        };
        st.blend = one_one_blend();
        for force_alpha in [false, true] {
            st.force_opaque_alpha = force_alpha;
            let (fast, raster) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, false);
            let (vm_tiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, true, false);
            let (untiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, true);
            assert!(raster.read_only_zless_quads > 0, "read-only early-Z path");
            assert!(raster.native_evals > 0, "native discard tape with aux");
            assert_identical(&fast, &vm_tiled);
            assert_identical(&fast, &untiled);
            assert_eq!(
                pixel(&fast, 2, 2),
                [0, 0, 0, 0],
                "depth-failing light leaves the clear color"
            );
            assert_ne!(pixel(&fast, 43, 19), [0, 0, 0, 0], "passing light blends");
        }
    }

    #[test]
    fn discard_blend_partial_quad_leaves_discarded_lanes_untouched() {
        const FS_HALF: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (mod(floor(gl_FragCoord.x), 2.0) < 0.5) discard;
    gl_FragColor = v_color;
}
"#;
        let prog = spot_program(FS_HALF);
        let fill = program();
        let (w, h) = (32u32, 32u32);
        let prepass = rect_quad(w as f32, h as f32, 0, 0, 32, 32, -0.6, [0.0; 4]);
        let verts = rect_quad(w as f32, h as f32, 0, 0, 32, 32, 0.0, [0.2, 0.4, 0.6, 0.5]);
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: false,
            func: CompareFunc::Greater,
            ..DepthState::default()
        };
        st.blend = one_one_blend();
        for force_alpha in [false, true] {
            st.force_opaque_alpha = force_alpha;
            let (fast, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, false);
            let (vm_tiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, true, false);
            let (untiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, true);
            assert_identical(&fast, &vm_tiled);
            assert_identical(&fast, &untiled);
            let alpha = if force_alpha { 255 } else { 128 };
            for y in 0..32usize {
                for x in 0..32usize {
                    let want = if x & 1 == 0 {
                        [0, 0, 0, 0]
                    } else {
                        [51, 102, 153, alpha]
                    };
                    assert_eq!(pixel(&fast, x, y), want, "pixel ({x}, {y})");
                }
            }
            let depth = fast.depth.as_ref().expect("depth attachment");
            assert!((depth[0] - 0.2).abs() < 1e-6, "read-only depth preserved");
        }
    }

    #[test]
    fn read_only_blend_discard_matches_untiled_across_depth_funcs_and_masks() {
        let prog = spot_program(FS_SPOT);
        let fill = program();
        let (w, h) = (64u32, 48u32);
        let prepass = spotlight_prepass(w, h);
        let verts = spotlight_quads(w, h);
        let cases = [
            (CompareFunc::Equal, false, false),
            (CompareFunc::Equal, false, true),
            (CompareFunc::Greater, false, false),
            (CompareFunc::Greater, false, true),
            (CompareFunc::Gequal, false, false),
            (CompareFunc::Less, false, false),
            (CompareFunc::Lequal, false, false),
            (CompareFunc::Less, true, false),
            (CompareFunc::Less, true, true),
            (CompareFunc::Lequal, true, false),
        ];
        for (func, write_mask, force_alpha) in cases {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: true,
                write_mask,
                func,
                ..DepthState::default()
            };
            st.blend = one_one_blend();
            st.force_opaque_alpha = force_alpha;
            let (fast, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, false);
            let (vm_tiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, true, false);
            let (untiled, _) =
                render_depth_blend(w, h, &fill, &prepass, &prog, &verts, &st, false, true);
            assert_identical(&fast, &vm_tiled);
            assert_identical(&fast, &untiled);
        }
    }

    fn assert_depth_bits_identical(a: &[f32], b: &[f32], label: &str) {
        assert_eq!(a.len(), b.len(), "{label} length");
        for (i, (x, y)) in a.iter().zip(b).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "{label} pixel {i}: {x} vs {y}");
        }
    }

    fn covering_tri(bias: f32) -> PreparedTri {
        let pos = [[-128.0, -128.0], [512.0, -128.0], [-128.0, 512.0]];
        let area = (pos[1][0] - pos[0][0]) * (pos[2][1] - pos[0][1])
            - (pos[1][1] - pos[0][1]) * (pos[2][0] - pos[0][0]);
        PreparedTri {
            pos,
            z: [0.15, 0.55, 0.85],
            inv_w: [1.0; 3],
            inv_area: 1.0 / area,
            depth_bias: bias,
            min: [-128, -128],
            max: [512, 512],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base: 0,
        }
    }

    fn depth_only_direct<const LEQUAL: bool>(
        prog: &CompiledProgram,
        tri: &PreparedTri,
        tile: Rect,
        init_depth: &[f32],
        mode: u8,
    ) -> (Vec<f32>, [u64; 16], u16, [u32; 16]) {
        let (w, h) = (64u32, 64u32);
        let mut t = RenderTarget::new(w, h, true, false).expect("render target");
        let mut cache = Box::new(TileCache::default());
        cache.depth.copy_from_slice(init_depth);
        cache.hiz_valid = true;
        cache.hiz_max = [1.0; 16];
        let viewport = Rect {
            x: 0,
            y: 0,
            w: w as i32,
            h: h as i32,
        };
        let st = DrawState {
            viewport,
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            ..DrawState::default()
        };
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: viewport,
            height: h as f32,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: false,
            has_depth: true,
            has_stencil: false,
            cache: CachePlan::default(),
            builtin_mask: 0,
            needs_depth: true,
            has_pixel_test: false,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        });
        let mut batch = Box::new(Batch::default());
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile_rect = tile;
        let x0 = tri.min[0].max(tile.x);
        let x1 = tri.max[0].min(tile.x + tile.w);
        let y0 = tri.min[1].max(tile.y);
        let y1 = tri.max[1].min(tile.y + tile.h);
        {
            let mut raster = Raster::new(
                &mut ctx,
                &[],
                &[],
                &mut batch,
                &mut t,
                Some(cache.as_mut()),
                &mut vm,
                None,
                &mut hiz,
                &mut consts,
                &mut tile_rect,
            );
            raster.hiz_track = true;
            zless_tri(&mut raster.zless, tri, x0, y0, x1, y1);
            match mode {
                0 => raster.depth_only_covered::<LEQUAL>(tri),
                1 => raster.depth_only_span::<LEQUAL, true>(tri, x0, y0, x1, y1),
                _ => raster.depth_only_span::<LEQUAL, false>(tri, x0, y0, x1, y1),
            }
            raster.tighten_hiz(tri);
        }
        let hiz_bits = cache.hiz_max.map(f32::to_bits);
        (cache.depth.to_vec(), hiz.written, hiz.tri_blocks, hiz_bits)
    }

    fn assert_depth_only_parity<const LEQUAL: bool>() {
        let prog = program();
        let init_all = [1.0f32; TILE_PIXELS];
        let mut init_mixed = [1.0f32; TILE_PIXELS];
        for (i, m) in init_mixed.iter_mut().enumerate() {
            *m = match i % 5 {
                0 => 0.05,
                1 => 0.35,
                2 => 0.75,
                3 => 0.0,
                _ => 1.0,
            };
        }
        let inits = [&init_all[..], &init_mixed[..]];
        for bias in [0.0f32, 0.06, -0.04] {
            let tri = covering_tri(bias);
            for (tx, ty) in [(0, 0), (1, 1), (3, 5)] {
                let tile = Rect {
                    x: tx,
                    y: ty,
                    w: TILE_SIZE,
                    h: TILE_SIZE,
                };
                for init in inits {
                    let covered = depth_only_direct::<LEQUAL>(&prog, &tri, tile, init, 0);
                    let span_covered = depth_only_direct::<LEQUAL>(&prog, &tri, tile, init, 1);
                    let span_bounds = depth_only_direct::<LEQUAL>(&prog, &tri, tile, init, 2);
                    let label = format!("lequal={LEQUAL} bias={bias} tile=({tx},{ty})");
                    assert_depth_bits_identical(&covered.0, &span_covered.0, &label);
                    assert_depth_bits_identical(&covered.0, &span_bounds.0, &label);
                    // Aligned tile origins share the quad grid, so Hi-Z block bits agree.
                    if (tx, ty) == (0, 0) {
                        assert_eq!(covered.1, span_covered.1, "{label} hiz written");
                        assert_eq!(covered.1, span_bounds.1, "{label} hiz written");
                        assert_eq!(covered.2, span_covered.2, "{label} hiz blocks");
                        assert_eq!(covered.2, span_bounds.2, "{label} hiz blocks");
                        assert_eq!(covered.3, span_covered.3, "{label} hiz max");
                        assert_eq!(covered.3, span_bounds.3, "{label} hiz max");
                    }
                }
            }
        }
    }

    #[test]
    fn depth_only_covered_matches_span_bit_exact() {
        assert_depth_only_parity::<false>();
        assert_depth_only_parity::<true>();
    }

    fn projected_vertex(w: f32, h: f32, x: f32, y: f32, z: f32, color: [f32; 4]) -> ClipVertex {
        let cx = (x / w) * 2.0 - 1.0;
        let cy = 1.0 - (y / h) * 2.0;
        varying(cx, cy, z, 1.0, &color)
    }

    fn prepass_scene(w: u32, h: u32) -> Vec<ClipVertex> {
        let (wf, hf) = (w as f32, h as f32);
        let mut verts = Vec::new();
        let red = [1.0, 0.0, 0.0, 1.0];
        let green = [0.0, 1.0, 0.0, 1.0];
        let a = projected_vertex(wf, hf, -128.0, -128.0, 0.85, red);
        let b = projected_vertex(wf, hf, 512.0, -128.0, 0.2, red);
        let c = projected_vertex(wf, hf, -128.0, 512.0, 0.55, red);
        verts.extend_from_slice(&[a, b, c]);
        let d = projected_vertex(wf, hf, 8.0, 8.0, 0.3, green);
        let e = projected_vertex(wf, hf, 56.0, 16.0, 0.7, green);
        let f = projected_vertex(wf, hf, 24.0, 60.0, 0.1, green);
        verts.extend_from_slice(&[d, e, f]);
        verts
    }

    #[test]
    fn depth_prepass_zequal_two_pass_matches_generic_bit_exact() {
        let prog = program();
        let (w, h) = (64u32, 64u32);
        let verts = prepass_scene(w, h);
        for func in [CompareFunc::Less, CompareFunc::Lequal] {
            for (factor, units) in [(0.0f32, 0.0f32), (1.25f32, 2.0f32)] {
                let mut prepass = state(w, h);
                prepass.depth = DepthState {
                    test_enabled: true,
                    write_mask: true,
                    func,
                    ..DepthState::default()
                };
                prepass.color_mask = [false; 4];
                prepass.polygon_offset_enabled = factor != 0.0;
                prepass.polygon_offset_factor = factor;
                prepass.polygon_offset_units = units;
                let mut equal = state(w, h);
                equal.depth = DepthState {
                    test_enabled: true,
                    write_mask: false,
                    func: CompareFunc::Equal,
                    ..DepthState::default()
                };
                equal.polygon_offset_enabled = factor != 0.0;
                equal.polygon_offset_factor = factor;
                equal.polygon_offset_units = units;
                let run = |generic: bool| -> (RenderTarget, Vec<f32>, Rasterizer) {
                    let mut t = target(w, h);
                    t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
                    t.clear_depth(1.0, true, None);
                    let mut raster = Rasterizer::new();
                    let mut vm = ShaderVm::new();
                    let prepass_st = if generic {
                        generic_state(prepass)
                    } else {
                        prepass
                    };
                    raster.draw_primitives(
                        PrimitiveMode::Triangles,
                        &verts,
                        &prog,
                        &[],
                        &NullSampler,
                        &prepass_st,
                        &mut t,
                        &mut vm,
                    );
                    let prepass_depth = t.depth.clone().expect("depth attachment");
                    t.clear_color([0.0, 0.0, 0.0, 0.0], [true; 4], None);
                    let equal_st = if generic { generic_state(equal) } else { equal };
                    raster.draw_primitives(
                        PrimitiveMode::Triangles,
                        &verts,
                        &prog,
                        &[],
                        &NullSampler,
                        &equal_st,
                        &mut t,
                        &mut vm,
                    );
                    (t, prepass_depth, raster)
                };
                let (fast, fast_prepass, fast_raster) = run(false);
                assert!(
                    fast_raster.read_only_zless_quads > 0,
                    "EQUAL pass must take the read-only early-Z path"
                );
                let (generic, generic_prepass, _) = run(true);
                let label = format!("func={func:?} offset=({factor},{units})");
                assert_depth_bits_identical(&fast_prepass, &generic_prepass, &label);
                assert_depth_bits_identical(
                    fast.depth.as_deref().expect("depth"),
                    generic.depth.as_deref().expect("depth"),
                    &label,
                );
                assert_eq!(
                    fast.primary_rgba8().expect("rgba8"),
                    generic.primary_rgba8().expect("rgba8"),
                    "{label} color"
                );
            }
        }
    }
}
