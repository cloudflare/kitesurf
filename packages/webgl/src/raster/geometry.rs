// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Margin, in pixels, added around a box before it is declared centre-free.
/// Edge functions evaluate in f32, so a centre this close to the box may still pass the
/// fill rule; keeping such slivers prepared preserves bit-exact coverage.
pub(super) const PIXEL_CENTER_GUARD: f64 = 1.0e-3;

/// True when the box `[min_x, max_x] x [min_y, max_y]` contains a pixel centre.
/// Centres are `x + 0.5`, so the covered integer range is
/// `[ceil(min - 0.5), floor(max - 0.5) + 1)`; `f64` keeps the bound math exact.
pub(super) fn covers_a_pixel_center(min_x: f32, max_x: f32, min_y: f32, max_y: f32) -> bool {
    let x0 = (min_x as f64 - 0.5 - PIXEL_CENTER_GUARD).ceil();
    let x1 = (max_x as f64 - 0.5 + PIXEL_CENTER_GUARD).floor() + 1.0;
    let y0 = (min_y as f64 - 0.5 - PIXEL_CENTER_GUARD).ceil();
    let y1 = (max_y as f64 - 0.5 + PIXEL_CENTER_GUARD).floor() + 1.0;
    x0 < x1 && y0 < y1
}

/// `1 / inv_w[0]` when every vertex shares one finite positive reciprocal, else `0.0`.
#[inline(always)]
pub(super) fn tri_affine_inv_inv_w(iw: [f32; 3]) -> f32 {
    if iw[0] >= f32::MIN_POSITIVE && iw[0].is_finite() && iw[0] == iw[1] && iw[1] == iw[2] {
        1.0 / iw[0]
    } else {
        0.0
    }
}

/// `gl_FragDepth` lanes of one batch quad, read from the `frag_out::DEPTH` output slot.
#[inline(always)]
pub(super) fn frag_depth_quad(batch: &Batch, ql: usize) -> Lane4 {
    let slot = frag_out::DEPTH as usize;
    batch.outs[slot / 4][slot % 4].0[ql]
}

/// One lane of the `gl_FragDepth` output, read in place so no vector is spilled to index it.
#[inline(always)]
pub(super) fn frag_depth_lane(batch: &Batch, ql: usize, li: usize) -> f32 {
    let slot = frag_out::DEPTH as usize;
    let row = &batch.outs[slot / 4][slot % 4];
    match li & 3 {
        0 => lane16_of(row, ql * 4),
        1 => lane16_of(row, ql * 4 + 1),
        2 => lane16_of(row, ql * 4 + 2),
        _ => lane16_of(row, ql * 4 + 3),
    }
}

/// One lane of the interpolated batch depth, read with a constant lane per branch.
#[inline(always)]
pub(super) fn depth_lane(batch: &Batch, ql: usize, li: usize) -> f32 {
    match li & 3 {
        0 => lane_of(batch.depth[ql], 0),
        1 => lane_of(batch.depth[ql], 1),
        2 => lane_of(batch.depth[ql], 2),
        _ => lane_of(batch.depth[ql], 3),
    }
}

/// Resolves `gl_FragDepth` to window depth: NaN keeps the interpolated `z`, then clamps.
#[inline(always)]
pub(super) fn resolve_frag_depth(written: f32, interpolated: f32) -> f32 {
    if written.is_nan() {
        interpolated
    } else {
        written.clamp(0.0, 1.0)
    }
}

impl PreparedTri {
    /// Directed edge `i` as a plane `a*x + b*y + c` with its fill rule.
    #[inline(always)]
    pub(super) fn edge(&self, i: usize) -> Edge {
        let p = self.pos[i];
        let q = self.pos[(i + 1) % 3];
        Edge {
            a: p[1] - q[1],
            b: q[0] - p[0],
            c: p[0] * q[1] - q[0] * p[1],
            top_left: (p[1] == q[1] && q[0] < p[0]) || (q[1] < p[1]),
        }
    }

    pub(super) fn edges(&self) -> [Edge; 3] {
        [self.edge(0), self.edge(1), self.edge(2)]
    }

    /// True when this triangle is a collapsed axis-aligned rect.
    #[inline(always)]
    pub(super) fn is_rect(&self) -> bool {
        self.inv_inv_w < 0.0
    }

    /// `1 / inv_w[0]` for an affine triangle, rect or not, else `0.0`.
    #[inline(always)]
    pub(super) fn affine_inv_inv_w(&self) -> f32 {
        self.inv_inv_w.abs()
    }
}

/// True when a collapsed rect triangle spans one whole tile inside the clip and target.
pub(super) fn rect_covers_tile(
    tri: &PreparedTri,
    tile: Rect,
    clip: Rect,
    width: i32,
    height: i32,
) -> bool {
    if !tri.is_rect() || tile.w != TILE_SIZE || tile.h != TILE_SIZE {
        return false;
    }
    let x1 = tile.x + TILE_SIZE;
    let y1 = tile.y + TILE_SIZE;
    if tile.x < clip.x || tile.y < clip.y || x1 > clip.x + clip.w || y1 > clip.y + clip.h {
        return false;
    }
    if tile.x < 0 || tile.y < 0 || x1 > width || y1 > height {
        return false;
    }
    tri.min[0] <= tile.x && tri.min[1] <= tile.y && tri.max[0] >= x1 && tri.max[1] >= y1
}

/// Acceptance threshold of one edge: top-left edges accept `e == 0`, the rest need `e > 0`.
/// Every positive f32 is at least the smallest subnormal, so `e >= threshold` is exact.
#[inline(always)]
pub(super) fn edge_threshold(top_left: bool) -> f32 {
    if top_left {
        0.0
    } else {
        f32::from_bits(1)
    }
}

/// Per-edge splat thresholds for the SIMD fill-rule compare.
#[inline(always)]
pub(super) fn edge_thresholds(edges: &[Edge; 3]) -> [Lane4; 3] {
    [
        Lane4::splat_f32(edge_threshold(edges[0].top_left)),
        Lane4::splat_f32(edge_threshold(edges[1].top_left)),
        Lane4::splat_f32(edge_threshold(edges[2].top_left)),
    ]
}

/// True when every corner of the tile's sample box `[xa, xb] x [ya, yb]` is inside `edge` by
/// a margin that survives f32 rounding. An affine edge is extremal at a box corner, so the
/// four corners decide the box.
#[inline(always)]
pub(super) fn edge_interior_box(edge: Edge, xa: f32, ya: f32, xb: f32, yb: f32) -> bool {
    let (a, b, c) = (edge.a, edge.b, edge.c);
    let (aa, ab, ac) = (a.abs(), b.abs(), c.abs());
    let eya = ya * b + c;
    let eyb = yb * b + c;
    // `|b| * |y| + |c|` is shared by the two x corners of a row.
    let mya = ab * ya.abs() + ac;
    let myb = ab * yb.abs() + ac;
    let (xa_abs, xb_abs) = (xa.abs(), xb.abs());
    let margin = EDGE_INTERIOR_MARGIN;
    xa * a + eya > (aa * xa_abs + mya) * margin
        && xb * a + eya > (aa * xb_abs + mya) * margin
        && xa * a + eyb > (aa * xa_abs + myb) * margin
        && xb * a + eyb > (aa * xb_abs + myb) * margin
}

/// True when every sample in the pixel box `[x0, x1) x [y0, y1)` passes every fill rule.
/// An affine edge is extremal at a box corner, so the four corner samples decide the box;
/// non-top-left edges need strict positivity because their rule is `>`.
#[inline(never)]
pub(super) fn box_interior(tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    let edges = tri.edges();
    let xa = x0 as f32 + 0.5;
    let xb = x1 as f32 - 0.5;
    let ya = y0 as f32 + 0.5;
    let yb = y1 as f32 - 0.5;
    for edge in &edges {
        // Same `x * a + (y * b + c)` order as the per-quad edge evaluation.
        let eya = ya * edge.b + edge.c;
        let eyb = yb * edge.b + edge.c;
        let c0 = xa * edge.a + eya;
        let c1 = xb * edge.a + eya;
        let c2 = xa * edge.a + eyb;
        let c3 = xb * edge.a + eyb;
        let inside = if edge.top_left {
            c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0 && c3 >= 0.0
        } else {
            c0 > 0.0 && c1 > 0.0 && c2 > 0.0 && c3 > 0.0
        };
        if !inside {
            return false;
        }
    }
    true
}

/// True when one triangle provably covers a full 32x32 tile inside the clip rect.
/// The four corner pixel centers are the extremes of the tile, so linear edge
/// functions stay strictly positive for every interior sample when the corners do.
pub(super) fn tri_covers_tile(
    tri: &PreparedTri,
    tile: Rect,
    clip: Rect,
    width: i32,
    height: i32,
) -> bool {
    if tile.w != TILE_SIZE || tile.h != TILE_SIZE {
        return false;
    }
    let x1 = tile.x + TILE_SIZE;
    let y1 = tile.y + TILE_SIZE;
    if tile.x < clip.x || tile.y < clip.y || x1 > clip.x + clip.w || y1 > clip.y + clip.h {
        return false;
    }
    if tile.x < 0 || tile.y < 0 || x1 > width || y1 > height {
        return false;
    }
    if tri.min[0] > tile.x || tri.min[1] > tile.y || tri.max[0] < x1 || tri.max[1] < y1 {
        return false;
    }
    let xa = tile.x as f32 + 0.5;
    let xb = x1 as f32 - 0.5;
    let ya = tile.y as f32 + 0.5;
    let yb = y1 as f32 - 0.5;
    edge_interior_box(tri.edge(0), xa, ya, xb, yb)
        && edge_interior_box(tri.edge(1), xa, ya, xb, yb)
        && edge_interior_box(tri.edge(2), xa, ya, xb, yb)
}
