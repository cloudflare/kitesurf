// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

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

/// Tile-local 8x8 block index of the 2x2 quad whose top-left pixel is `(qx, qy)`.
#[inline(always)]
pub(super) fn hiz_block(qx: i32, qy: i32, tile: Rect) -> usize {
    hiz_block_local(qx - tile.x, qy - tile.y)
}

/// Tile-local 8x8 block index from already tile-local coordinates.
#[inline(always)]
pub(super) fn hiz_block_local(lx: i32, ly: i32) -> usize {
    let lx = lx.clamp(0, TILE_SIZE - 1);
    let ly = ly.clamp(0, TILE_SIZE - 1);
    (((ly >> 3) << 2) | (lx >> 3)) as usize
}

/// Records the pixels of a 2x2 sub-quad a coarse-VRS flush wrote, with the depth it stored.
/// A sub-quad on a block boundary spans two blocks, but its pixels are still block-local.
/// A full in-tile quad whose pixels share one 8x8 block is the common case and updates that
/// block with one read-modify-write instead of four per-pixel iterations.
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
    if m == 0xF {
        let lx = qx - tile_x;
        let ly = qy - tile_y;
        if (lx as u32) < (TILE_SIZE - 1) as u32 && (ly as u32) < (TILE_SIZE - 1) as u32 {
            let cx = lx & 7;
            let cy = ly & 7;
            if cx < 7 && cy < 7 {
                let b = (((ly >> 3) << 2) | (lx >> 3)) as usize & 15;
                let bit = (cy * 8 + cx) as u32;
                written[b] |= (0b11u64 << bit) | (0b11u64 << (bit + 8));
                if non_finite & m != 0 {
                    // Stored as 1.0, which can exceed the inherited bound; force a taint.
                    written_z[b] = f32::INFINITY;
                    return true;
                }
                let mut zmax = z0;
                if z1 > zmax {
                    zmax = z1;
                }
                if z2 > zmax {
                    zmax = z2;
                }
                if z3 > zmax {
                    zmax = z3;
                }
                if zmax > written_z[b] {
                    written_z[b] = zmax;
                }
                return false;
            }
        }
    }
    note_block_quad_slow(
        written, written_z, qx, qy, tile_x, tile_y, z0, z1, z2, z3, non_finite, m,
    )
}

/// Partial-coverage or block-boundary branch of `note_block_quad`, outlined from the VRS loop.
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
        if non_finite & (1 << i) != 0 {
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

/// Writes back only the rows each plane actually modified, returning the row count stored.
pub(super) fn store_tile(
    cache: &TileCache,
    target: &mut RenderTarget,
    tile: Rect,
    ctx: &DrawCtx,
    row_min: i32,
    row_max: i32,
) -> usize {
    let tw = (target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
    let width = target.width as usize;
    let row_bytes = width * 4;
    let x_byte = tile.x as usize * 4;
    let copy_bytes = tw * 4;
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
    let mut written = 0usize;
    let mut color_stored = false;
    let mut depth_stored = false;
    let mut stencil_stored = false;
    if plan.color {
        let mut bits = cache.dirty_color & span;
        if bits != 0 {
            if let Some(ColorPlane::Rgba8(plane)) = target.colors[0].as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * row_bytes + x_byte;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) = (
                        cache.color.get(src..src + tw),
                        plane.get_mut(dst..dst + copy_bytes),
                    ) else {
                        continue;
                    };
                    dst_row.copy_from_slice(row.as_flattened());
                    written += 1;
                    color_stored = true;
                }
            }
        }
    }
    if plan.depth_store {
        let mut bits = cache.dirty_depth & span;
        if bits != 0 {
            if let Some(plane) = target.depth.as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * width + tile.x as usize;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) =
                        (cache.depth.get(src..src + tw), plane.get_mut(dst..dst + tw))
                    else {
                        continue;
                    };
                    dst_row.copy_from_slice(row);
                    written += 1;
                    depth_stored = true;
                }
            }
        }
    }
    if plan.stencil_store {
        let mut bits = cache.dirty_stencil & span;
        if bits != 0 {
            if let Some(plane) = target.stencil.as_mut() {
                while bits != 0 {
                    let r = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let dst = (tile.y as usize + r) * width + tile.x as usize;
                    let src = r * TILE_STRIDE;
                    let (Some(row), Some(dst_row)) = (
                        cache.stencil.get(src..src + tw),
                        plane.get_mut(dst..dst + tw),
                    ) else {
                        continue;
                    };
                    dst_row.copy_from_slice(row);
                    written += 1;
                    stencil_stored = true;
                }
            }
        }
    }
    let rect = Rect {
        x: tile.x,
        y: tile.y + lo as i32,
        w: tw as i32,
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
