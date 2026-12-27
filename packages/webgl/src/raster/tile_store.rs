// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::i8x16_shuffle;

/// Recomputes the per-8x8 `max_z` bound from the depth rows this draw loaded.
/// Blocks with no loaded row get `1.0`, which can never reject a `[0, 1]` triangle.
pub(super) fn compute_hiz(cache: &mut TileCache, row_lo: usize, row_hi: usize) -> bool {
    if row_lo >= row_hi {
        return false;
    }
    for by in 0..4usize {
        let r0 = (by * 8).max(row_lo);
        let r1 = ((by * 8 + 8).min(row_hi)).max(r0);
        for bx in 0..4usize {
            let idx = (by << 2) | bx;
            if r0 >= r1 {
                cache.hiz_max[idx] = 1.0;
                continue;
            }
            let mut acc = Lane4::splat_f32(f32::NEG_INFINITY);
            for r in r0..r1 {
                let base = (r * TILE_STRIDE + bx * 8) & (TILE_PIXELS - 8);
                let lo = Lane4::from_f32s(
                    cache.depth[base],
                    cache.depth[base + 1],
                    cache.depth[base + 2],
                    cache.depth[base + 3],
                );
                let hi = Lane4::from_f32s(
                    cache.depth[base + 4],
                    cache.depth[base + 5],
                    cache.depth[base + 6],
                    cache.depth[base + 7],
                );
                acc = acc.max(lo).max(hi);
            }
            let v = acc.to_f32s();
            let max = v[0].max(v[1]).max(v[2]).max(v[3]);
            cache.hiz_max[idx] = if max.is_finite() { max } else { 1.0 };
        }
    }
    true
}

/// Tile-local 8x8 block index from already tile-local coordinates.
#[inline(always)]
pub(super) fn hiz_block_local(lx: i32, ly: i32) -> usize {
    let lx = lx.clamp(0, TILE_SIZE - 1);
    let ly = ly.clamp(0, TILE_SIZE - 1);
    (((ly >> 3) << 2) | (lx >> 3)) as usize
}

/// Horizontal maximum of a quad's lanes, left-biased so equal lanes keep the earliest.
#[inline(always)]
fn lane4_max(v: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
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
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let z = v.to_f32s();
        let mut max = z[0];
        if z[1] > max {
            max = z[1];
        }
        if z[2] > max {
            max = z[2];
        }
        if z[3] > max {
            max = z[3];
        }
        max
    }
}

/// Canonical lane mask of the active pixels in a 4-bit quad coverage mask.
#[inline(always)]
fn quad_lane_mask(m: u32) -> Lane4 {
    Lane4::from_bits([
        0u32.wrapping_sub(m & 1),
        0u32.wrapping_sub((m >> 1) & 1),
        0u32.wrapping_sub((m >> 2) & 1),
        0u32.wrapping_sub((m >> 3) & 1),
    ])
}

/// Records the pixels of a 2x2 sub-quad a coarse-VRS flush wrote, with the depth it stored.
/// Any in-tile quad whose pixels share one 8x8 block updates that block in one branchless
/// read-modify-write; only a block-boundary or out-of-tile quad takes the scalar fallback.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn note_block_quad(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    qx: i32,
    qy: i32,
    tile_x: i32,
    tile_y: i32,
    z0: f32,
    z1: f32,
    z2: f32,
    z3: f32,
    non_finite: u32,
    m: u32,
) -> bool {
    let m = m & 0xF;
    if m == 0 {
        return false;
    }
    let lx = qx - tile_x;
    let ly = qy - tile_y;
    if (lx as u32) < (TILE_SIZE - 1) as u32
        && (ly as u32) < (TILE_SIZE - 1) as u32
        && (lx & 7) < 7
        && (ly & 7) < 7
    {
        let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
        let bit = ((ly & 7) * 8 + (lx & 7)) as u32;
        let q4 = u64::from(m & 3) | (u64::from(m & 0xC) << 6);
        written[b] |= q4 << bit;
        let z = Lane4::from_f32s(z0, z1, z2, z3);
        let finite = z.abs().lt(Lane4::splat_f32(f32::INFINITY));
        let (zmax, active_nonfinite) = if m == 0xF {
            (lane4_max(z), !finite.mask_all())
        } else {
            let active = quad_lane_mask(m);
            let active_z = Lane4::select(active, z, Lane4::splat_f32(f32::NEG_INFINITY));
            (lane4_max(active_z), active.andnot(finite).mask_any())
        };
        if ((non_finite & m) != 0) | active_nonfinite {
            // Stored as 1.0, which can exceed the inherited bound; force a taint.
            written_z[b] = f32::INFINITY;
            return true;
        }
        if zmax > written_z[b] {
            written_z[b] = zmax;
        }
        return false;
    }
    note_block_quad_slow(
        written, written_z, qx, qy, tile_x, tile_y, z0, z1, z2, z3, non_finite, m,
    )
}

/// Block-boundary or out-of-tile branch of `note_block_quad`, outlined from the VRS loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn note_block_quad_slow(
    written: &mut [u64; 16],
    written_z: &mut [f32; 16],
    qx: i32,
    qy: i32,
    tile_x: i32,
    tile_y: i32,
    z0: f32,
    z1: f32,
    z2: f32,
    z3: f32,
    non_finite: u32,
    m: u32,
) -> bool {
    let mut tainted = false;
    for i in 0..4 {
        if m & (1 << i) == 0 {
            continue;
        }
        let z = match i {
            0 => z0,
            1 => z1,
            2 => z2,
            _ => z3,
        };
        let lx = qx + (i & 1) - tile_x;
        let ly = qy + (i >> 1) - tile_y;
        if lx < 0 || ly < 0 || lx >= TILE_SIZE || ly >= TILE_SIZE {
            continue;
        }
        let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
        let bit = ((ly & 7) * 8 + (lx & 7)) as u32;
        written[b] |= 1u64 << bit;
        if non_finite & (1 << i) != 0 || !z.is_finite() {
            // Stored as 1.0, which can exceed the inherited bound; force a taint.
            written_z[b] = f32::INFINITY;
            tainted = true;
            continue;
        }
        // The bound must cover the depth the flush actually stored, not the raw interpolation.
        if z > written_z[b] {
            written_z[b] = z;
        }
    }
    tainted
}

/// Stencil and partial-coverage branch of the solid fill path, outlined from the hot loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn solid_or_stencil_quad_slow(
    cache: &mut TileCache,
    state: &DrawState,
    front: bool,
    qx: i32,
    qy: i32,
    tile: Rect,
    cov_bits: u32,
    packed: Option<[u8; 4]>,
    write_color: bool,
    stencil_on: bool,
    zless: &mut ZlessTri,
) {
    // Store through the caller's early-Z struct so the optimizer treats this call as
    // modifying it and reloads the per-triangle vectors instead of spilling them.
    zless.sink = qx as u32;
    let face = stencil_face(state, front);
    let func = face.func;
    let ref_val = face.ref_val;
    let read_mask = face.read_mask;
    let write_mask = face.write_mask;
    let fail = face.fail;
    let zpass = face.zpass;
    let ref_masked = ref_val & read_mask;
    let mut dirty_stencil = 0u32;
    let mut dirty_color = 0u32;
    let mut m = cov_bits;
    while m != 0 {
        let i = m.trailing_zeros() as usize;
        m &= m - 1;
        let px = qx + (i as i32 & 1);
        let py = qy + (i as i32 >> 1);
        let idx = ((py - tile.y) as usize * TILE_STRIDE + (px - tile.x) as usize) & TILE_MASK;
        if stencil_on {
            let cur = cache.stencil[idx];
            let pass = func.test_u8(ref_masked, cur & read_mask);
            let op = if pass { zpass } else { fail };
            let next = op.apply(cur, ref_val);
            cache.stencil[idx] = (cur & !write_mask) | (next & write_mask);
            dirty_stencil |= row_mask(idx);
            if !pass {
                continue;
            }
        }
        if write_color {
            if let Some(packed) = packed {
                cache.color[idx] = packed;
                dirty_color |= row_mask(idx);
            }
        }
    }
    cache.dirty_stencil |= dirty_stencil;
    cache.dirty_color |= dirty_color;
}

/// Fills one clipped row segment with a constant color and depth in the tile cache.
#[inline(never)]
pub(super) fn fill_color_depth_span(
    cache: &mut TileCache,
    base: usize,
    lx0: usize,
    lx1: usize,
    px: [u8; 4],
    z: f32,
) {
    if let Some(span) = cache.color.get_mut(base + lx0..base + lx1) {
        span.fill(px);
    }
    if let Some(span) = cache.depth.get_mut(base + lx0..base + lx1) {
        span.fill(z);
    }
}

/// True when scalar span math cannot overflow or produce NaN for this triangle.
pub(super) fn const_span_safe(tri: &PreparedTri) -> bool {
    const LIMIT: f32 = 1.0e6;
    let edges = tri.edges();
    edges.iter().all(|edge| {
        edge.a.is_finite()
            && edge.b.is_finite()
            && edge.c.is_finite()
            && edge.a.abs() <= LIMIT
            && edge.b.abs() <= LIMIT
            && edge.c.abs() <= LIMIT
    }) && tri.z.iter().all(|z| z.is_finite() && z.abs() <= LIMIT)
        && tri.depth_bias.is_finite()
        && tri.depth_bias.abs() <= LIMIT
        && tri.inv_area.is_finite()
        && tri.inv_area.abs() <= LIMIT
}

/// Narrows `[lo, hi)` by edge `edge` and returns the packed `(lo << 32) | hi`.
#[inline(never)]
pub(super) fn clip_edge_pos(tri: &PreparedTri, edge: usize, lo: i32, hi: i32, py: i32) -> u64 {
    let (p, q) = match edge {
        0 => (tri.pos[0], tri.pos[1]),
        1 => (tri.pos[1], tri.pos[2]),
        _ => (tri.pos[2], tri.pos[0]),
    };
    let (p0, p1, q0, q1) = (p[0], p[1], q[0], q[1]);
    let a = p1 - q1;
    let b = q0 - p0;
    let c = p0 * q1 - q0 * p1;
    let y = py as f32 + 0.5;
    let product = y * b;
    let ey = product + c;
    let top_left = (p1 == q1 && q0 < p0) || (q1 < p1);
    let threshold = if top_left { 0.0 } else { f32::from_bits(1) };
    clip_edge_interval(lo, hi, a, ey, threshold)
}

/// Edge value at sample column `x` for one edge from its two screen vertices.
#[inline(always)]
pub(super) fn edge_pos_at(x: i32, p: [f32; 2], q: [f32; 2], y: f32) -> f32 {
    let a = p[1] - q[1];
    let b = q[0] - p[0];
    let c = p[0] * q[1] - q[0] * p[1];
    let product = y * b;
    let ey = product + c;
    edge_at(x, a, ey)
}

/// Early-Z pass mask of one constant-depth row; high 32 bits hold skipped block count.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn const_z_row_pass<const LEQUAL: bool>(
    cache: &TileCache,
    tile: Rect,
    lo: i32,
    hi: i32,
    py: i32,
    z: f32,
    skip_blocks: u16,
) -> u64 {
    let ly = py - tile.y;
    let by = (ly >> 3) as u32;
    let bx0 = ((lo - tile.x) >> 3) as u32;
    let bx1 = ((hi - 1 - tile.x) >> 3) as u32;
    let base = ly as usize * TILE_STRIDE;
    let mut row_pass = 0u32;
    let mut skipped = 0u32;
    for bx in bx0..=bx1 {
        let b = ((by << 2) | bx) as usize & 15;
        if skip_blocks != 0 && skip_blocks & (1 << b) != 0 {
            skipped += 1;
            continue;
        }
        let block_x0 = tile.x + (bx as i32) * 8;
        let seg_lo = lo.max(block_x0);
        let seg_hi = hi.min(block_x0 + 8);
        let col0 = (seg_lo - block_x0) as usize;
        let col1 = (seg_hi - block_x0) as usize;
        let block_col = (block_x0 - tile.x) as usize;
        let mut c = 0usize;
        while c < 8 {
            if c >= col0 && c < col1 {
                let lx = block_col + c;
                let cur = cache.depth[(base + lx) & TILE_MASK];
                let pass = if LEQUAL { z <= cur } else { z < cur };
                if pass {
                    row_pass |= 1u32 << (lx & 31);
                }
            }
            c += 1;
        }
    }
    row_pass as u64 | ((skipped as u64) << 32)
}

/// Clamped interpolated depth of one pixel, matching `interp_depth_lane` and its clamp.
#[inline(never)]
pub(super) fn const_sloped_z(tri: &PreparedTri, x: i32, py: i32) -> f32 {
    let p0 = tri.pos[0];
    let p1 = tri.pos[1];
    let p2 = tri.pos[2];
    let y = py as f32 + 0.5;
    let e0 = edge_pos_at(x, p0, p1, y);
    let e2 = edge_pos_at(x, p2, p0, y);
    let inv_area = tri.inv_area;
    let w2 = e0 * inv_area;
    let w1 = e2 * inv_area;
    let z0 = tri.z[0];
    let dz1 = tri.z[1] - z0;
    let dz2 = tri.z[2] - z0;
    let mut z = z0 + w1 * dz1;
    z += w2 * dz2;
    let bias = tri.depth_bias;
    if bias != 0.0 {
        z += bias;
    }
    z.max(0.0).clamp(0.0, 1.0)
}

/// Edge value at sample column `x`, in the same order as the Lane4 edge evaluation.
#[inline(always)]
pub(super) fn edge_at(x: i32, a: f32, ey: f32) -> f32 {
    let sx = x as f32 + 0.5;
    let product = sx * a;
    product + ey
}

/// True when one edge accepts the sample at column `x`.
#[inline(always)]
pub(super) fn edge_hit(x: i32, a: f32, ey: f32, threshold: f32) -> bool {
    edge_at(x, a, ey) >= threshold
}

/// Narrows `[lo, hi)` to the columns one edge accepts; `a` is monotone in `x`.
#[inline(never)]
pub(super) fn clip_edge_interval(lo: i32, hi: i32, a: f32, ey: f32, threshold: f32) -> u64 {
    let mut out_lo = lo;
    let mut out_hi = hi;
    if out_lo < out_hi {
        if a > 0.0 {
            if !edge_hit(out_hi - 1, a, ey, threshold) {
                out_lo = out_hi;
            } else if !edge_hit(out_lo, a, ey, threshold) {
                let mut l = out_lo;
                let mut r = out_hi;
                while l < r {
                    let m = l + ((r - l) >> 1);
                    if edge_hit(m, a, ey, threshold) {
                        r = m;
                    } else {
                        l = m + 1;
                    }
                }
                out_lo = l;
            }
        } else if a < 0.0 {
            if !edge_hit(out_lo, a, ey, threshold) {
                out_lo = out_hi;
            } else if !edge_hit(out_hi - 1, a, ey, threshold) {
                let mut l = out_lo;
                let mut r = out_hi;
                while l < r {
                    let m = l + ((r - l) >> 1);
                    if edge_hit(m, a, ey, threshold) {
                        l = m + 1;
                    } else {
                        r = m;
                    }
                }
                out_hi = l;
            }
        } else if !edge_hit(out_lo, a, ey, threshold) {
            out_lo = out_hi;
        }
    }
    ((out_lo as u32 as u64) << 32) | out_hi as u32 as u64
}

/// True when a triangle whose minimum depth is `min_z` cannot pass against `max_z`.
/// `LESS` needs strictness because equal depth fails; `LEQUAL` accepts it.
#[inline(always)]
pub(super) fn hiz_rejects(min_z: f32, max_z: f32, lequal: bool) -> bool {
    if lequal {
        min_z > max_z
    } else {
        min_z >= max_z
    }
}

/// Byte length of one full-width RGBA8 tile row.
const TILE_COLOR_ROW_BYTES: usize = TILE_STRIDE * 4;

/// Copies dirty tile rows selected by `bits` from a row-major tile plane into a strided
/// target plane. Full-width rows copy fixed chunks; partial rows copy `cols` elements
/// from `src_col`. Rows past the target are skipped; returns the number of rows copied.
#[inline]
fn copy_dirty_rows<T: Copy, const ROW: usize>(
    dst: &mut [T],
    src: &[T],
    src_col: usize,
    cols: usize,
    dst_base: usize,
    dst_stride: usize,
    bits: u32,
) -> usize {
    if dst_stride == 0 {
        return 0;
    }
    let Some(tail) = dst.get_mut(dst_base..) else {
        return 0;
    };
    let (rows, _) = src.as_chunks::<ROW>();
    let full = src_col == 0 && cols == ROW && dst_stride >= ROW;
    let mut bits = bits;
    let mut copied = 0usize;
    for (src_row, dst_chunk) in rows.iter().zip(tail.chunks_mut(dst_stride)) {
        let dirty = bits & 1 != 0;
        bits >>= 1;
        if dirty {
            copied += copy_dirty_row::<T, ROW>(dst_chunk, src_row, full, src_col, cols);
        }
        if bits == 0 {
            break;
        }
    }
    copied
}

/// Copies one tile row into the start of a target row chunk when it fits.
#[inline]
fn copy_dirty_row<T: Copy, const ROW: usize>(
    dst: &mut [T],
    src: &[T; ROW],
    full: bool,
    src_col: usize,
    cols: usize,
) -> usize {
    if full {
        let Some((dst_row, _)) = dst.split_first_chunk_mut::<ROW>() else {
            return 0;
        };
        *dst_row = *src;
        return 1;
    }
    let (Some(src_row), Some(dst_row)) = (src.get(src_col..src_col + cols), dst.get_mut(..cols))
    else {
        return 0;
    };
    dst_row.copy_from_slice(src_row);
    1
}

/// Writes back only the rows and columns each plane actually modified.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn store_tile(
    cache: &TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
    col_min: i32,
    col_max: i32,
) -> usize {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    let row_bytes = width * 4;
    let col_lo = col_min.clamp(0, tw as i32) as usize;
    let col_hi = col_max.clamp(col_lo as i32, tw as i32) as usize;
    let copy_cols = col_hi - col_lo;
    let x_byte = tile.x as usize * 4 + col_lo * 4;
    let plan = ctx.cache;
    let lo = row_min.clamp(0, TILE_SIZE) as usize;
    let hi = row_max.clamp(0, TILE_SIZE) as usize;
    if lo >= hi {
        return 0;
    }
    // The dirty bits already sit inside this span; intersecting keeps a stray bit honest.
    let span = if hi >= TILE_SIZE as usize {
        !0u32 << lo
    } else {
        (!0u32 << lo) & (!0u32 >> (32 - hi))
    };
    if ((cache.dirty_color | cache.dirty_depth | cache.dirty_stencil) & span) != 0 {
        target.samples_passed = true;
    }
    let mut written = 0usize;
    let mut color_stored = false;
    let mut depth_stored = false;
    let mut stencil_stored = false;
    if plan.color {
        let bits = cache.dirty_color & span;
        if bits != 0 {
            if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_mut() {
                let copied = copy_dirty_rows::<u8, TILE_COLOR_ROW_BYTES>(
                    plane,
                    cache.color.as_flattened(),
                    col_lo * 4,
                    copy_cols * 4,
                    tile.y as usize * row_bytes + x_byte,
                    row_bytes,
                    bits,
                );
                written += copied;
                color_stored |= copied != 0;
            }
        }
    }
    if plan.depth_store {
        let bits = cache.dirty_depth & span;
        if bits != 0 {
            if let Some(plane) = target.depth.as_mut() {
                let copied = copy_dirty_rows::<f32, TILE_STRIDE>(
                    plane,
                    &cache.depth,
                    col_lo,
                    copy_cols,
                    tile.y as usize * width + tile.x as usize + col_lo,
                    width,
                    bits,
                );
                written += copied;
                depth_stored |= copied != 0;
            }
        }
    }
    if plan.stencil_store {
        let bits = cache.dirty_stencil & span;
        if bits != 0 {
            if let Some(plane) = target.stencil.as_mut() {
                let copied = copy_dirty_rows::<u8, TILE_STRIDE>(
                    plane,
                    &cache.stencil,
                    col_lo,
                    copy_cols,
                    tile.y as usize * width + tile.x as usize + col_lo,
                    width,
                    bits,
                );
                written += copied;
                stencil_stored |= copied != 0;
            }
        }
    }
    let rect = Rect {
        x: tile.x + col_lo as i32,
        y: tile.y + lo as i32,
        w: copy_cols as i32,
        h: (hi - lo) as i32,
    };
    if color_stored {
        target.mark_color0_dirty(rect);
    }
    if depth_stored {
        target.mark_depth_dirty(rect);
    }
    if stencil_stored {
        target.mark_stencil_dirty(rect);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINS: [(i32, i32); 26] = [
        (0, 0),
        (2, 4),
        (6, 14),
        (8, 8),
        (16, 24),
        (30, 30),
        (1, 1),
        (3, 5),
        (9, 8),
        (8, 9),
        (17, 14),
        (29, 29),
        (7, 0),
        (0, 7),
        (7, 7),
        (15, 16),
        (23, 7),
        (31, 0),
        (0, 31),
        (30, 31),
        (31, 30),
        (31, 31),
        (-1, 0),
        (-2, 2),
        (32, 0),
        (0, 32),
    ];

    fn expected_bits(lx: i32, ly: i32, m: u32) -> [u64; 16] {
        let mut bits = [0u64; 16];
        for i in 0..4u32 {
            if m & (1 << i) == 0 {
                continue;
            }
            let px = lx + (i as i32 & 1);
            let py = ly + (i as i32 >> 1);
            if px < 0 || py < 0 || px >= TILE_SIZE || py >= TILE_SIZE {
                continue;
            }
            let b = (((py >> 3) << 2) | (px >> 3)) as usize & 15;
            bits[b] |= 1u64 << ((py & 7) * 8 + (px & 7));
        }
        bits
    }

    fn expected_z_and_taint(
        lx: i32,
        ly: i32,
        z: [f32; 4],
        non_finite: u32,
        m: u32,
        initial_z: [f32; 16],
    ) -> ([f32; 16], bool) {
        let mut out = initial_z;
        let mut tainted = false;
        for i in 0..4u32 {
            if m & (1 << i) == 0 {
                continue;
            }
            let px = lx + (i as i32 & 1);
            let py = ly + (i as i32 >> 1);
            if px < 0 || py < 0 || px >= TILE_SIZE || py >= TILE_SIZE {
                continue;
            }
            let b = (((py >> 3) << 2) | (px >> 3)) as usize & 15;
            if non_finite & (1 << i) != 0 || !z[i as usize].is_finite() {
                out[b] = f32::INFINITY;
                tainted = true;
            } else if z[i as usize] > out[b] {
                out[b] = z[i as usize];
            }
        }
        (out, tainted)
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_parity(
        tile_x: i32,
        tile_y: i32,
        lx: i32,
        ly: i32,
        z: [f32; 4],
        non_finite: u32,
        m: u32,
        initial_written: [u64; 16],
        initial_z: [f32; 16],
    ) {
        let qx = tile_x + lx;
        let qy = tile_y + ly;
        let mut fast_written = initial_written;
        let mut fast_z = initial_z;
        let fast_tainted = note_block_quad(
            &mut fast_written,
            &mut fast_z,
            qx,
            qy,
            tile_x,
            tile_y,
            z[0],
            z[1],
            z[2],
            z[3],
            non_finite,
            m,
        );
        let mut slow_written = initial_written;
        let mut slow_z = initial_z;
        let slow_tainted = note_block_quad_slow(
            &mut slow_written,
            &mut slow_z,
            qx,
            qy,
            tile_x,
            tile_y,
            z[0],
            z[1],
            z[2],
            z[3],
            non_finite,
            m,
        );
        let bits = expected_bits(lx, ly, m);
        let mut want_written = initial_written;
        for (want, extra) in want_written.iter_mut().zip(bits.iter()) {
            *want |= *extra;
        }
        let (want_z, want_tainted) = expected_z_and_taint(lx, ly, z, non_finite, m, initial_z);
        let label =
            format!("tile=({tile_x},{tile_y}) lx={lx} ly={ly} m={m:#x} nf={non_finite:#x} z={z:?}");
        assert_eq!(fast_written, want_written, "{label}: fast bits");
        assert_eq!(slow_written, want_written, "{label}: slow bits");
        assert_eq!(fast_tainted, want_tainted, "{label}: fast taint");
        assert_eq!(slow_tainted, want_tainted, "{label}: slow taint");
        for (i, (got, want)) in fast_z.iter().zip(want_z.iter()).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "{label}: fast z[{i}]");
        }
        for (i, (got, want)) in slow_z.iter().zip(want_z.iter()).enumerate() {
            assert_eq!(got.to_bits(), want.to_bits(), "{label}: slow z[{i}]");
        }
    }

    #[test]
    fn note_block_quad_matches_slow_for_all_masks_and_origins() {
        let z_sets = [
            [0.125f32, 0.25, 0.5, 0.75],
            [0.0, -0.0, 0.0, -0.0],
            [0.75, 0.5, 0.25, 0.125],
            [-1.0, 2.0, 0.0, 0.5],
        ];
        let tiles = [(0, 0), (3, 5), (-4, 7)];
        let initial_written: [u64; 16] =
            core::array::from_fn(|i| 0x0101_0101_0101_0101u64.rotate_left((i as u32 * 4) & 63));
        let initial_z_sets = [
            core::array::from_fn(|i| 0.05 + i as f32 * 0.01),
            core::array::from_fn(|i| if i & 1 == 0 { -0.0 } else { 0.0 }),
            core::array::from_fn(|i| if i & 1 == 0 { f32::NEG_INFINITY } else { 0.5 }),
        ];
        for &(tile_x, tile_y) in &tiles {
            for &(lx, ly) in &ORIGINS {
                for m in 0..=15u32 {
                    for z in z_sets {
                        for non_finite in [0u32, 0x5, 0xF] {
                            for initial_z in initial_z_sets {
                                assert_parity(
                                    tile_x,
                                    tile_y,
                                    lx,
                                    ly,
                                    z,
                                    non_finite,
                                    m,
                                    initial_written,
                                    initial_z,
                                );
                            }
                        }
                    }
                }
            }
        }
        for m in [0x10u32, 0x1F, 0xFF] {
            assert_parity(
                0,
                0,
                2,
                4,
                [0.125, 0.25, 0.5, 0.75],
                0,
                m,
                initial_written,
                initial_z_sets[0],
            );
        }
    }

    #[test]
    fn note_block_quad_taints_only_active_nonfinite_lanes() {
        let origins = [(0, 0), (2, 4), (1, 1), (9, 8), (7, 0), (0, 7), (31, 31)];
        let nonfinite = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        for &(lx, ly) in &origins {
            for m in 0..=15u32 {
                for lane in 0..4u32 {
                    for &bad in &nonfinite {
                        let mut z = [0.1f32, 0.2, 0.3, 0.4];
                        z[lane as usize] = bad;
                        let initial_written = [0u64; 16];
                        let initial_z = [0.5f32; 16];
                        assert_parity(0, 0, lx, ly, z, 0, m, initial_written, initial_z);
                        let active = m & (1 << lane) != 0;
                        let px = lx + (lane as i32 & 1);
                        let py = ly + (lane as i32 >> 1);
                        let in_tile = px >= 0 && py >= 0 && px < TILE_SIZE && py < TILE_SIZE;
                        let mut written = initial_written;
                        let mut written_z = initial_z;
                        let tainted = note_block_quad(
                            &mut written,
                            &mut written_z,
                            lx,
                            ly,
                            0,
                            0,
                            z[0],
                            z[1],
                            z[2],
                            z[3],
                            0,
                            m,
                        );
                        let label = format!("lx={lx} ly={ly} m={m:#x} lane={lane} bad={bad}");
                        if active && in_tile {
                            let b = (((py >> 3) << 2) | (px >> 3)) as usize & 15;
                            assert!(tainted, "{label}: active nonfinite must taint");
                            assert_eq!(
                                written_z[b].to_bits(),
                                f32::INFINITY.to_bits(),
                                "{label}: active nonfinite bound"
                            );
                        } else {
                            assert!(!tainted, "{label}: inactive nonfinite must not taint");
                            for (got, want) in written_z.iter().zip(initial_z.iter()) {
                                assert_eq!(got.to_bits(), want.to_bits(), "{label}: bound");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn note_block_quad_nonfinite_flag_masks_with_active_lanes() {
        let origins = [(0, 0), (2, 4), (1, 1), (7, 0)];
        for &(lx, ly) in &origins {
            for m in 0..=15u32 {
                for lane in 0..4u32 {
                    let z = [0.1f32, 0.2, 0.3, 0.4];
                    let non_finite = 1u32 << lane;
                    let initial_written = [0u64; 16];
                    let initial_z = [0.5f32; 16];
                    assert_parity(0, 0, lx, ly, z, non_finite, m, initial_written, initial_z);
                    let active = m & (1 << lane) != 0;
                    let mut written = initial_written;
                    let mut written_z = initial_z;
                    let tainted = note_block_quad(
                        &mut written,
                        &mut written_z,
                        lx,
                        ly,
                        0,
                        0,
                        z[0],
                        z[1],
                        z[2],
                        z[3],
                        non_finite,
                        m,
                    );
                    assert_eq!(tainted, active, "lx={lx} ly={ly} m={m:#x} lane={lane}");
                }
            }
        }
    }

    #[test]
    fn note_block_quad_empty_mask_is_a_no_op() {
        for &(lx, ly) in &ORIGINS {
            for z in [
                [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5],
                [0.1, 0.2, 0.3, 0.4],
            ] {
                let written = [0x0101_0101_0101_0101u64; 16];
                let written_z = core::array::from_fn(|i| 0.05 + i as f32 * 0.01);
                let mut fast_written = written;
                let mut fast_z = written_z;
                let tainted = note_block_quad(
                    &mut fast_written,
                    &mut fast_z,
                    lx,
                    ly,
                    0,
                    0,
                    z[0],
                    z[1],
                    z[2],
                    z[3],
                    0xF,
                    0,
                );
                assert!(!tainted, "lx={lx} ly={ly}: empty mask tainted");
                assert_eq!(fast_written, written);
                for (got, want) in fast_z.iter().zip(written_z.iter()) {
                    assert_eq!(got.to_bits(), want.to_bits());
                }
            }
        }
    }
}
