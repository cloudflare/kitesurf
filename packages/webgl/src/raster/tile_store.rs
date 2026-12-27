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

/// Dirty rows of one plane inside the stored span, or zero when the plane is not stored.
#[inline(always)]
fn dirty_bits(enabled: bool, dirty: u32, span: u32) -> u32 {
    if enabled {
        dirty & span
    } else {
        0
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
    let (tw, width, _) = tile_geometry(target, tile);
    let plan = ctx.cache;
    let lo = row_min.clamp(0, TILE_SIZE) as usize;
    let hi = row_max.clamp(0, TILE_SIZE) as usize;
    if lo >= hi {
        return 0;
    }
    // The dirty bits already sit inside this span; intersecting keeps a stray bit honest.
    let span = row_range_mask(lo, hi);
    if ((cache.dirty_color | cache.dirty_depth | cache.dirty_stencil) & span) != 0 {
        target.samples_passed = true;
    }
    let tile_y = usize::try_from(tile.y).unwrap_or(usize::MAX);
    let color = color_geom(tile, width, tw);
    let scalar = scalar_geom(tile, width, tw);
    let mut written = 0usize;
    let color_bits = dirty_bits(plan.color, cache.dirty_color, span);
    let color_stored = match target.colors[0].as_mut() {
        Some(ColorPlane::Rgba8(plane)) if color_bits != 0 => {
            let n = store_rows(
                cache.color.as_flattened(),
                plane.as_mut_slice(),
                color,
                tile_y,
                color_bits,
            );
            written += n;
            n > 0
        }
        _ => false,
    };
    let depth_bits = dirty_bits(plan.depth_store, cache.dirty_depth, span);
    let depth_stored = match crate::target::depth_plane_mut(&mut target.depth) {
        Some(plane) if depth_bits != 0 => {
            let n = store_rows(&cache.depth, plane, scalar, tile_y, depth_bits);
            written += n;
            n > 0
        }
        _ => false,
    };
    let stencil_bits = dirty_bits(plan.stencil_store, cache.dirty_stencil, span);
    let stencil_stored = match target.stencil.as_mut() {
        Some(plane) if stencil_bits != 0 => {
            let n = store_rows(
                &cache.stencil,
                plane.as_mut_slice(),
                scalar,
                tile_y,
                stencil_bits,
            );
            written += n;
            n > 0
        }
        _ => false,
    };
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
