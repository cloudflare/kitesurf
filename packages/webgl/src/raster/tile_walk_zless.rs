// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Loads a 2x2 depth quad from a tile cache whose four pixels lie inside the tile.
#[inline(always)]
fn load_depth_quad_tile_interior(cache: &TileCache, idx: usize) -> Lane4 {
    let idx = idx.min(TILE_PIXELS - 2 - TILE_STRIDE);
    let Some(&[a, b]) = cache.depth.get(idx..idx + 2) else {
        return Lane4::splat_f32(1.0);
    };
    let bot = idx + TILE_STRIDE;
    let Some(&[c, d]) = cache.depth.get(bot..bot + 2) else {
        return Lane4::splat_f32(1.0);
    };
    Lane4::from_f32s(a, b, c, d)
}

/// Loads a 2x2 depth quad at a masked tile index, folding edge lanes back into the tile.
#[inline(always)]
fn load_depth_quad_tile_edge(cache: &TileCache, depth_idx: u32) -> Lane4 {
    let col = depth_idx & (TILE_SIZE as u32 - 1);
    let row = (depth_idx >> 5) & (TILE_SIZE as u32 - 1);
    if col < TILE_SIZE as u32 - 1 && row < TILE_SIZE as u32 - 1 {
        return load_depth_quad_tile_interior(cache, (row * TILE_STRIDE as u32 + col) as usize);
    }
    let c0 = col as usize;
    let c1 = ((col + 1) & (TILE_SIZE as u32 - 1)) as usize;
    let r0 = row as usize * TILE_STRIDE;
    let r1 = ((row + 1) & (TILE_SIZE as u32 - 1)) as usize * TILE_STRIDE;
    Lane4::from_f32s(
        cache.depth[(r0 + c0) & TILE_MASK],
        cache.depth[(r0 + c1) & TILE_MASK],
        cache.depth[(r1 + c0) & TILE_MASK],
        cache.depth[(r1 + c1) & TILE_MASK],
    )
}

/// Loads two adjacent 2x2 depth quads from a tile cache at a top-left index inside the tile.
#[inline(always)]
fn load_depth_pair_tile(cache: &TileCache, idx: usize) -> (Lane4, Lane4) {
    let idx = idx.min(TILE_PIXELS - 4 - TILE_STRIDE);
    let Some(&[a, b, c, d]) = cache.depth.get(idx..idx + 4) else {
        return (Lane4::splat_f32(1.0), Lane4::splat_f32(1.0));
    };
    let bot_idx = idx + TILE_STRIDE;
    let Some(&[e, f, g, h]) = cache.depth.get(bot_idx..bot_idx + 4) else {
        return (Lane4::splat_f32(1.0), Lane4::splat_f32(1.0));
    };
    split_depth_pair(Lane4::from_f32s(a, b, c, d), Lane4::from_f32s(e, f, g, h))
}

/// Splits two contiguous depth rows into the left and right 2x2 quads.
#[inline(always)]
fn split_depth_pair(top: Lane4, bot: Lane4) -> (Lane4, Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let left = Lane4(i8x16_shuffle::<
            0,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            16,
            17,
            18,
            19,
            20,
            21,
            22,
            23,
        >(top.0, bot.0));
        let right = Lane4(i8x16_shuffle::<
            8,
            9,
            10,
            11,
            12,
            13,
            14,
            15,
            24,
            25,
            26,
            27,
            28,
            29,
            30,
            31,
        >(top.0, bot.0));
        (left, right)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let t = top.to_f32s();
        let d = bot.to_f32s();
        (
            Lane4::from_f32s(t[0], t[1], d[0], d[1]),
            Lane4::from_f32s(t[2], t[3], d[2], d[3]),
        )
    }
}

/// Loads one uncached depth quad whose four pixels the clipped box proved inside the target.
#[inline(always)]
fn load_depth_quad_target_interior(depth: &[f32], width: usize, qx: i32, qy: i32) -> Option<Lane4> {
    let idx = qy as usize * width + qx as usize;
    let (Some(&[a, b]), Some(&[c, d])) = (
        depth.get(idx..idx + 2),
        depth.get(idx + width..idx + width + 2),
    ) else {
        return None;
    };
    Some(Lane4::from_f32s(a, b, c, d))
}

/// Loads one uncached depth quad, checking its 2x2 box once before the row loads.
#[inline(always)]
fn load_depth_quad_target_checked(
    depth: &[f32],
    width: usize,
    height: usize,
    qx: i32,
    qy: i32,
) -> Option<Lane4> {
    if qx < 0 || qy < 0 {
        return None;
    }
    let (xu, yu) = (qx as usize, qy as usize);
    if xu + 1 >= width || yu + 1 >= height {
        return None;
    }
    let idx = yu * width + xu;
    let (Some(&[a, b]), Some(&[c, d])) = (
        depth.get(idx..idx + 2),
        depth.get(idx + width..idx + width + 2),
    ) else {
        return None;
    };
    Some(Lane4::from_f32s(a, b, c, d))
}

/// Loads two uncached depth quads whose pixels the clipped box proved inside the target.
#[inline(always)]
fn load_depth_pair_target_interior(
    depth: &[f32],
    width: usize,
    qx: i32,
    qy: i32,
) -> Option<(Lane4, Lane4)> {
    let idx = qy as usize * width + qx as usize;
    let (Some(&[a, b, c, d]), Some(&[e, f, g, h])) = (
        depth.get(idx..idx + 4),
        depth.get(idx + width..idx + width + 4),
    ) else {
        return None;
    };
    Some(split_depth_pair(
        Lane4::from_f32s(a, b, c, d),
        Lane4::from_f32s(e, f, g, h),
    ))
}

/// Loads two uncached depth quads, checking their 2x4 box once before the row loads.
#[inline(always)]
fn load_depth_pair_target_checked(
    depth: &[f32],
    width: usize,
    height: usize,
    qx: i32,
    qy: i32,
) -> Option<(Lane4, Lane4)> {
    if qx < 0 || qy < 0 {
        return None;
    }
    let (xu, yu) = (qx as usize, qy as usize);
    if xu + 3 >= width || yu + 1 >= height {
        return None;
    }
    let idx = yu * width + xu;
    let (Some(&[a, b, c, d]), Some(&[e, f, g, h])) = (
        depth.get(idx..idx + 4),
        depth.get(idx + width..idx + width + 4),
    ) else {
        return None;
    };
    Some(split_depth_pair(
        Lane4::from_f32s(a, b, c, d),
        Lane4::from_f32s(e, f, g, h),
    ))
}

/// Reciprocal of an edge `x` slope in f64, or `0.0` for a near-vertical edge.
#[inline(always)]
fn edge_inv_dx(a: f32) -> f64 {
    let a = a as f64;
    if a.abs() > 1e-12 {
        1.0 / a
    } else {
        0.0
    }
}

/// One edge's precomputed analytic span constants in f64.
#[derive(Clone, Copy, Default)]
struct TriEdgeSpan {
    b: f64,
    c: f64,
    /// `1 / a` for an x-direction edge, or `|a| * x_abs` for a near-vertical one.
    aux: f64,
    /// Acceptance threshold minus the f32 error bound.
    k0: f64,
    /// Acceptance threshold plus the f32 error bound.
    k1: f64,
    /// True for a near-vertical edge that bounds `x` only through `aux`.
    vertical: bool,
}

/// Per-tile analytic span constants, built once before the row loop.
pub(super) struct TriRowCtx {
    edges: [TriEdgeSpan; 3],
    x_end: i32,
    usable: bool,
}

impl TriRowCtx {
    /// Disabled context whose rows keep the full clipped AABB span.
    pub(super) const fn disabled() -> Self {
        Self {
            edges: [TriEdgeSpan {
                b: 0.0,
                c: 0.0,
                aux: 0.0,
                k0: 0.0,
                k1: 0.0,
                vertical: false,
            }; 3],
            x_end: 0,
            usable: false,
        }
    }
}

/// Static disabled context for covered walks that never consult a row span.
pub(super) static DISABLED_SPAN_CTX: TriRowCtx = TriRowCtx::disabled();

/// Clipped tile AABB size at which analytic row spans pay for their setup: eight quads wide
/// and six quad rows tall, so at least 48 quads are pruned before the f64 setup is amortized.
const ZLESS_SPAN_MIN_W: i32 = 16;
const ZLESS_SPAN_MIN_H: i32 = 12;

/// True when the clipped tile box is large enough for analytic row spans to pay off.
#[inline(always)]
pub(super) fn zless_use_row_spans(x0: i32, y0: i32, x1: i32, y1: i32) -> bool {
    x1 - x0 >= ZLESS_SPAN_MIN_W && y1 - y0 >= ZLESS_SPAN_MIN_H
}

/// Builds the analytic span context for one clipped tile box, skipping tiny or
/// overflowing triangles so the walk falls back to the full AABB.
#[inline(never)]
pub(super) fn tri_row_ctx(tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> TriRowCtx {
    let mut ctx = TriRowCtx::disabled();
    ctx.x_end = x1;
    if x1 - x0 <= 4
        || x0.abs() > (1 << 23)
        || x1.abs() > (1 << 23)
        || y0.abs() > (1 << 23)
        || y1.abs() > (1 << 23)
    {
        return ctx;
    }
    let x_abs = x0.abs().max(x1.abs()) as f64 + 2.0;
    let y_abs = y0.abs().max(y1.abs()) as f64 + 2.0;
    let edges = tri.edges();
    for (slot, edge) in ctx.edges.iter_mut().zip(edges.iter()) {
        let a = edge.a as f64;
        let b = edge.b as f64;
        let c = edge.c as f64;
        if !a.is_finite() || !b.is_finite() || !c.is_finite() {
            return ctx;
        }
        let mag = a.abs() * x_abs + b.abs() * y_abs + c.abs();
        if !mag.is_finite() || mag > 1.0e30 {
            return ctx;
        }
        let inv_a = edge_inv_dx(edge.a);
        // Upper bound on the f32 evaluation error of `x*a + (y*b + c)`.
        let err = mag * 1.0e-5 + 1.0e-20;
        let th = if edge.top_left {
            0.0
        } else {
            f32::from_bits(1) as f64
        };
        let vertical = inv_a == 0.0;
        *slot = TriEdgeSpan {
            b,
            c,
            aux: if vertical { a.abs() * x_abs } else { inv_a },
            k0: th - err,
            k1: th + err,
            vertical,
        };
    }
    ctx.usable = true;
    ctx
}

/// Packs four span bounds relative to `x_start` into one `u64` scalar return.
#[inline(always)]
pub(super) fn pack_row_span(x_start: i32, x0: i32, x1: i32, f0: i32, f1: i32) -> u64 {
    let o0 = (x0 - x_start) as u16 as u64;
    let o1 = (x1 - x_start) as u16 as u64;
    let f0 = (f0 - x_start) as u16 as u64;
    let f1 = (f1 - x_start) as u16 as u64;
    o0 | (o1 << 16) | (f0 << 32) | (f1 << 48)
}

/// Conservative analytic quad-origin span for one row strip `[y, y + dy]`.
/// Samples span `x_start + 0.5 .. x_end - 0.5` and `y + 0.5 .. y + dy + 0.5`.
/// Returns outer and full origin bounds packed as 16-bit offsets from `x_start`;
/// `full` covers origins whose samples all pass every edge.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn tri_row_span(ctx: &TriRowCtx, y: i32, dy: i32, x_start: i32, step: i32) -> u64 {
    let x_end = ctx.x_end;
    if !ctx.usable || x_end - x_start <= 5 {
        return pack_row_span(x_start, x_start, x_end, x_start, x_start);
    }
    let y_lo = y as f64 + 0.5;
    let y_hi = (y + dy) as f64 + 0.5;
    let right = step as f64 - 0.5;
    let mut lo = f64::NEG_INFINITY;
    let mut hi = f64::INFINITY;
    let mut flo = f64::NEG_INFINITY;
    let mut fhi = f64::INFINITY;
    let mut full = true;
    for edge in &ctx.edges {
        let yb0 = edge.b * y_lo + edge.c;
        let yb1 = edge.b * y_hi + edge.c;
        let (my_lo, my_hi) = if yb0 <= yb1 { (yb0, yb1) } else { (yb1, yb0) };
        if edge.vertical {
            if my_hi + edge.aux < edge.k0 {
                return 0;
            }
            if my_lo - edge.aux < edge.k1 {
                full = false;
            }
            continue;
        }
        if edge.aux > 0.0 {
            let q = (edge.k0 - my_hi) * edge.aux - right;
            if q > lo {
                lo = q;
            }
            let fq = (edge.k1 - my_lo) * edge.aux - 0.5;
            if fq > flo {
                flo = fq;
            }
        } else {
            let q = (edge.k0 - my_hi) * edge.aux - 0.5;
            if q < hi {
                hi = q;
            }
            let fq = (edge.k1 - my_lo) * edge.aux - right;
            if fq < fhi {
                fhi = fq;
            }
        }
    }
    // Truncating casts round both bounds conservatively toward the span.
    let x0i = (lo as i32).max(x_start);
    let x1i = (hi as i32).min(x_end - 1);
    if x0i > x1i {
        return 0;
    }
    let align = step - 1;
    let span0 = (x0i & !align).max(x_start);
    let span1 = (x1i + 1).min(x_end);
    if span0 >= span1 {
        return 0;
    }
    if !full {
        return pack_row_span(x_start, span0, span1, x_start, x_start);
    }
    let f0i = (flo as i32).saturating_add(1).max(span0);
    let f1i = (fhi as i32).saturating_sub(1).min(span1 - 1);
    if f0i > f1i {
        return pack_row_span(x_start, span0, span1, x_start, x_start);
    }
    let full0 = (f0i + align) & !align;
    let full1 = (f1i + 1).min(span1);
    if full0 >= full1 {
        return pack_row_span(x_start, span0, span1, x_start, x_start);
    }
    pack_row_span(x_start, span0, span1, full0, full1)
}

/// Runtime-indexed wide-box span dispatch, so `wasm-opt` cannot re-inline the analytic
/// loop into the small-box walk and restore its frame and register pressure.
type ZlessWideFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri);

fn zless_wide_less_fine_nocache(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<false, false, false>(t);
}
fn zless_wide_less_vrs_nocache(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<false, true, false>(t);
}
fn zless_wide_less_fine_cached(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<false, false, true>(t);
}
fn zless_wide_less_vrs_cached(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<false, true, true>(t);
}
fn zless_wide_lequal_fine_nocache(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<true, false, false>(t);
}
fn zless_wide_lequal_vrs_nocache(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<true, true, false>(t);
}
fn zless_wide_lequal_fine_cached(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<true, false, true>(t);
}
fn zless_wide_lequal_vrs_cached(r: &mut Raster<'_>, t: &PreparedTri) {
    r.zless_span_wide::<true, true, true>(t);
}

/// Index is `(lequal << 2) | (vrs << 1) | cached`.
const ZLESS_WIDE: [ZlessWideFn; 8] = [
    zless_wide_less_fine_nocache,
    zless_wide_less_fine_cached,
    zless_wide_less_vrs_nocache,
    zless_wide_less_vrs_cached,
    zless_wide_lequal_fine_nocache,
    zless_wide_lequal_fine_cached,
    zless_wide_lequal_vrs_nocache,
    zless_wide_lequal_vrs_cached,
];

/// Dispatches wide boxes through the table from runtime flags, so `wasm-opt` keeps the
/// analytic loop out of the small-box callers and never folds the table index.
#[cold]
#[inline(never)]
fn zless_span_wide_dispatch(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    lequal: bool,
    vrs: bool,
    cached: bool,
) {
    let idx = ((lequal as usize) << 2) | ((vrs as usize) << 1) | (cached as usize);
    ZLESS_WIDE[idx](r, t);
}

/// Runtime-indexed uncached early-Z span dispatch, so each of the eight monomorphized walks
/// keeps its own frame and stays out of one 54 KB function.
type ZlessNoCacheFn = for<'a, 'b> fn(&'a mut Raster<'b>, &PreparedTri, i32, i32, i32, i32);

fn zless_nocache_less_fine_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<false, false, false, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_less_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<false, true, false, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_less_vrs_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<false, false, true, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_less_vrs_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<false, true, true, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_lequal_fine_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<true, false, false, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_lequal_fine_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<true, true, false, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_lequal_vrs_bounds(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<true, false, true, false>(t, x0, y0, x1, y1);
}
fn zless_nocache_lequal_vrs_covered(
    r: &mut Raster<'_>,
    t: &PreparedTri,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) {
    r.zless_span_impl::<true, true, true, false>(t, x0, y0, x1, y1);
}

/// Index is `(lequal << 2) | (covered << 1) | vrs`.
const ZLESS_NOCACHE: [ZlessNoCacheFn; 8] = [
    zless_nocache_less_fine_bounds,
    zless_nocache_less_vrs_bounds,
    zless_nocache_less_fine_covered,
    zless_nocache_less_vrs_covered,
    zless_nocache_lequal_fine_bounds,
    zless_nocache_lequal_vrs_bounds,
    zless_nocache_lequal_fine_covered,
    zless_nocache_lequal_vrs_covered,
];

/// `a * b + c`, fused on `+relaxed-simd`; other targets keep the mul-then-add order
/// so the host parity tests stay bit-exact.
#[inline(always)]
fn lane_mul_add(a: Lane4, b: Lane4, c: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "relaxed-simd"))]
    {
        a.mul_add(b, c)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "relaxed-simd")))]
    {
        a.mul(b).add(c)
    }
}

/// Window depth from the barycentric weights, fused on `+relaxed-simd`; other targets
/// keep the add order so the host parity tests stay bit-exact.
#[inline(always)]
fn zless_depth_lane(zc: &Triple, w1: Lane4, w2: Lane4) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "relaxed-simd"))]
    {
        w2.mul_add(zc[2], w1.mul_add(zc[1], zc[0]))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "relaxed-simd")))]
    {
        zc[0].add(w1.mul(zc[1])).add(w2.mul(zc[2]))
    }
}

/// Window depth plus bias from the barycentric weights; see `zless_depth_lane`.
#[inline(always)]
fn zless_depth_biased(zc: &Triple, w1: Lane4, w2: Lane4, bias: f32) -> Lane4 {
    let z = zless_depth_lane(zc, w1, w2);
    if bias != 0.0 {
        z.add(Lane4::splat_f32(bias))
    } else {
        z
    }
}

impl<'a> Raster<'a> {
    /// VRS-packed early-Z quad walk: each covered quad stages a 2x2 centre sample.
    #[inline(never)]
    pub(super) fn zless_span_vrs<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        if self.cache.is_some() {
            self.zless_span_impl::<LEQUAL, COVERED, true, true>(tri, x0, y0, x1, y1);
        } else {
            self.zless_span_nocache(tri, x0, y0, x1, y1, LEQUAL, COVERED, true);
        }
    }

    /// Fine per-quad early-Z walk: each covered quad fills one batch slot through
    /// `queue_generic_quad`, keeping the interpolation loop out of this function.
    #[inline(never)]
    pub(super) fn zless_span_fine<const LEQUAL: bool, const COVERED: bool>(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        if self.cache.is_some() {
            self.zless_span_impl::<LEQUAL, COVERED, false, true>(tri, x0, y0, x1, y1);
        } else {
            self.zless_span_nocache(tri, x0, y0, x1, y1, LEQUAL, COVERED, false);
        }
    }

    /// Span entry for uncached targets (MRT early-Z), dispatched through the table so each
    /// depth func/coverage/VRS walk keeps its own frame instead of one 54 KB function.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn zless_span_nocache(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        lequal: bool,
        covered: bool,
        vrs: bool,
    ) {
        let idx = ((lequal as usize) << 2) | ((covered as usize) << 1) | (vrs as usize);
        ZLESS_NOCACHE[idx](self, tri, x0, y0, x1, y1);
    }

    /// Boundary depth-pair load for a span without a tile cache; rare screen-edge fallback.
    #[cold]
    #[inline(never)]
    fn zless_depth_pair_nocache_edge(&self, qx: i32, qy: i32) -> (Lane4, Lane4) {
        match self.load_depth_pair(qx, qy) {
            Some(pair) => pair,
            None => self.load_depth_pair_fallback(qx, qy),
        }
    }

    /// Boundary depth-quad load for a span without a tile cache.
    #[cold]
    #[inline(never)]
    fn zless_depth_quad_nocache_edge(&self, qx: i32, qy: i32) -> Lane4 {
        self.load_depth_quad(qx, qy)
    }

    /// Depth-pair load for a span without a tile cache, one box check then two row loads.
    #[inline(always)]
    fn zless_depth_pair_nocache(&self, qx: i32, qy: i32, interior: bool) -> (Lane4, Lane4) {
        let Some(depth) = self.target.depth.as_deref() else {
            return (Lane4::splat_f32(1.0), Lane4::splat_f32(1.0));
        };
        let width = self.target.width as usize;
        let pair = if interior {
            load_depth_pair_target_interior(depth, width, qx, qy)
        } else {
            let height = self.target.height as usize;
            load_depth_pair_target_checked(depth, width, height, qx, qy)
        };
        match pair {
            Some(pair) => pair,
            None => self.zless_depth_pair_nocache_edge(qx, qy),
        }
    }

    /// Depth-quad load for a span without a tile cache, one box check then two row loads.
    #[inline(always)]
    fn zless_depth_quad_nocache(&self, qx: i32, qy: i32, interior: bool) -> Lane4 {
        let Some(depth) = self.target.depth.as_deref() else {
            return Lane4::splat_f32(1.0);
        };
        let width = self.target.width as usize;
        let quad = if interior {
            load_depth_quad_target_interior(depth, width, qx, qy)
        } else {
            let height = self.target.height as usize;
            load_depth_quad_target_checked(depth, width, height, qx, qy)
        };
        match quad {
            Some(quad) => quad,
            None => self.zless_depth_quad_nocache_edge(qx, qy),
        }
    }

    /// True when a queued quad already starts at `(qx, qy)`, comparing packed origins.
    #[inline(always)]
    fn zless_pending_has_quad<const VRS: bool>(&self, qx: i32, qy: i32) -> bool {
        if VRS {
            let queued = self.batch.vrs_quads.min(VRS_QUADS);
            let pos = &self.batch.vrs_pos[..queued];
            let key = pack_vrs_origin(qx, qy);
            let mut i = 0;
            while i < pos.len() {
                if pos[i] == key {
                    return true;
                }
                i += 1;
            }
            false
        } else {
            self.batch.has_quad(qx, qy)
        }
    }

    /// True when either covered quad of a horizontal pair already has a queued origin.
    /// One pass over the queued origins checks both quads, halving the scan loads.
    #[inline(always)]
    fn zless_pending_has_pair<const VRS: bool>(
        &self,
        qx: i32,
        qxb: i32,
        qy: i32,
        cov_a: u32,
        cov_b: u32,
    ) -> bool {
        if VRS {
            let a_on = cov_a != 0;
            let b_on = cov_b != 0;
            if !a_on && !b_on {
                return false;
            }
            let queued = self.batch.vrs_quads.min(VRS_QUADS);
            if queued == 0 {
                return false;
            }
            let pos = &self.batch.vrs_pos[..queued];
            // Matching keys are `key` and, when both quads are covered, `key + 2`; clearing
            // bit 1 accepts both with one mask test per queued origin.
            let both = a_on & b_on;
            let key = if a_on {
                pack_vrs_origin(qx, qy)
            } else {
                pack_vrs_origin(qxb, qy)
            };
            let match_mask = !(u64::from(both) << 1);
            for &p in pos {
                if p.wrapping_sub(key) & match_mask == 0 {
                    return true;
                }
            }
            false
        } else {
            (cov_a != 0 && self.batch.has_quad(qx, qy))
                || (cov_b != 0 && self.batch.has_quad(qxb, qy))
        }
    }

    /// Wide-box early-Z quad walk with analytic per-row span clipping. Outlined through
    /// `ZLESS_WIDE` so narrow boxes keep the unclipped-AABB loop and its register allocation.
    /// Uses the per-triangle state set by `zless_span_impl` before dispatch.
    #[inline(never)]
    fn zless_span_wide<const LEQUAL: bool, const VRS: bool, const CACHED: bool>(
        &mut self,
        tri: &PreparedTri,
    ) {
        let (x0, y0, x1, y1) = (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        let ctx = tri_row_ctx(tri, x0, y0, x1, y1);
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        let bx0 = ((x0 - tile.x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile.x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        let x_start = x0 & !1;
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile.y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        cache.hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let packed = tri_row_span(&ctx, qy, 1, x_start, 2);
            let span_x0 = x_start + (packed as u16 as i32);
            let span_x1 = x_start + ((packed >> 16) as u16 as i32);
            if span_x0 >= span_x1 {
                qy += 2;
                continue;
            }
            let full_x0 = x_start + ((packed >> 32) as u16 as i32);
            let full_x1 = x_start + ((packed >> 48) as u16 as i32);
            let has_full = full_x0 < full_x1;
            let ys = quad_ys(qy, &self.zless);
            self.zless.ey = [
                lane_mul_add(self.zless.eb[0], ys, self.zless.ec[0]),
                lane_mul_add(self.zless.eb[1], ys, self.zless.ec[1]),
                lane_mul_add(self.zless.eb[2], ys, self.zless.ec[2]),
            ];
            let pair_y = (ly as u32) < (TILE_SIZE - 1) as u32;
            let row_y_mask = 0xFu32
                & if qy < y0 { !0b0011 } else { 0xFu32 }
                & if qy + 1 >= y1 { !0b1100 } else { 0xFu32 };
            let row_interior = row_y_mask == 0xF;
            let row_skip = if skip_blocks != 0 && (ly & 7) != 7 {
                let by = ((ly as u32) >> 3) & 3;
                (skip_blocks >> (by << 2)) & 0xF
            } else {
                0
            };
            let depth_row = ((ly as u32) & (TILE_SIZE as u32 - 1)) << 5;
            let mut qx = span_x0;
            while qx < span_x1 {
                let lx = qx - tile.x;
                if row_skip != 0 && (lx & 7) != 7 && row_skip & (1 << ((lx >> 3) & 3)) != 0 {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        cache.hiz_skips += 1;
                    }
                    qx += 2;
                    continue;
                }
                let pair_ok = qx + 2 < span_x1 && pair_y && (lx as u32) <= (TILE_SIZE - 4) as u32;
                if pair_ok {
                    let lxb = lx + 2;
                    let skip_b =
                        row_skip != 0 && (lxb & 7) != 7 && row_skip & (1 << ((lxb >> 3) & 3)) != 0;
                    if !skip_b {
                        let interior = row_interior && qx >= x_int0 && qx + 2 < x_int1;
                        let bounds = row_y_mask | (u32::from(interior) << 4);
                        let depth_idx = depth_row | ((lx as u32) & (TILE_SIZE as u32 - 1));
                        self.zless_span_wide_pair::<LEQUAL, VRS, CACHED>(
                            tri,
                            qx,
                            qy,
                            depth_idx as usize,
                            bounds,
                            src,
                            has_full && qx >= full_x0 && qx + 2 < full_x1,
                        );
                        qx += 4;
                        continue;
                    }
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                let depth_idx = depth_row | ((lx as u32) & (TILE_SIZE as u32 - 1));
                if has_full && qx >= full_x0 && qx < full_x1 {
                    self.zless_quad::<LEQUAL, true, VRS, CACHED>(
                        tri, qx, qy, depth_idx, interior, src,
                    );
                } else {
                    self.zless_quad::<LEQUAL, false, VRS, CACHED>(
                        tri, qx, qy, depth_idx, interior, src,
                    );
                }
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
        self.tighten_hiz(tri);
    }

    /// Commits one wide-box quad pair, taking the edge-free covered variant when the
    /// analytic full span proved every sample inside.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn zless_span_wide_pair<const LEQUAL: bool, const VRS: bool, const CACHED: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        depth_idx: usize,
        bounds: u32,
        src: &[f32],
        full: bool,
    ) {
        if full {
            self.zless_quad_pair::<LEQUAL, true, VRS, CACHED, true>(
                tri, qx, qy, depth_idx, bounds, src,
            );
        } else {
            self.zless_quad_pair::<LEQUAL, false, VRS, CACHED, true>(
                tri, qx, qy, depth_idx, bounds, src,
            );
        }
    }

    /// The early-Z quad walk over one clipped tile box. `COVERED` skips the fill-rule compare
    /// when the caller proved every sample inside, leaving coverage to the bounds mask. The
    /// per-triangle constants stay in `ZlessTri` and the quad sample point is rebuilt from the
    /// scalar `qx`, so no vector stays live across a flush call or a loop stack check.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_span_impl<
        const LEQUAL: bool,
        const COVERED: bool,
        const VRS: bool,
        const CACHED: bool,
    >(
        &mut self,
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) {
        let stride = self.ctx.vary_stride;
        let vary = self.vary;
        // The binner always appends `3 * vary_stride` interleaved varying values per triangle.
        let Some(src) = vary.get(tri.vary_base..tri.vary_base + 3 * stride) else {
            return;
        };
        // A batch left by another triangle can only hold quads at other pixels, so its
        // front-facing mismatch can flush once here instead of once per quad below.
        if self.pending_len() > 0 && tri.front_facing != self.batch.front {
            self.flush();
        }
        zless_tri(&mut self.zless, tri, x0, y0, x1, y1);
        // Small boxes keep the unclipped-AABB loop; wide boxes take the outlined analytic walk.
        if !COVERED && zless_use_row_spans(x0, y0, x1, y1) {
            zless_span_wide_dispatch(self, tri, LEQUAL, VRS, CACHED);
            return;
        }
        let tile = *self.tile;
        let skip_blocks = self.hiz_skip_mask::<LEQUAL>(tri);
        // Horizontal 8x8 blocks touched by the clipped box, so a rejected block row can
        // skip all four quad rows of its 8-pixel band at once.
        let bx0 = ((x0 - tile.x) >> 3) as u32;
        let bx1 = ((x1 - 1 - tile.x) >> 3) as u32;
        let x_blocks = ((1u16 << (bx1 - bx0 + 1)) - 1) << bx0;
        // Sample points are half-integers, so `+ 0.5` here is exact and equals the previous
        // scanline's `+ 2.0` step bit for bit: no edge drift either way.
        let x_start = x0 & !1;
        // Quads wholly inside the clipped box need no per-lane bounds mask.
        let x_int0 = (x0 + 1) & !1;
        let x_int1 = x1 - 1;
        let mut qy = y0 & !1;
        while qy < y1 {
            let ly = qy - tile.y;
            if skip_blocks != 0 && (ly as u32) < TILE_SIZE as u32 && (ly & 7) == 0 {
                let by = (ly >> 3) as u32;
                let row = x_blocks << (by << 2);
                if skip_blocks & row == row {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        let rows = ((y1.min(qy + 8) - qy + 1) / 2) as usize;
                        let cols = ((x1 - x_start + 1) / 2) as usize;
                        cache.hiz_skips += rows * cols;
                    }
                    qy += 8;
                    continue;
                }
            }
            let ys = quad_ys(qy, &self.zless);
            let ey0 = lane_mul_add(self.zless.eb[0], ys, self.zless.ec[0]);
            let ey1 = lane_mul_add(self.zless.eb[1], ys, self.zless.ec[1]);
            let ey2 = lane_mul_add(self.zless.eb[2], ys, self.zless.ec[2]);
            self.zless.ey = [ey0, ey1, ey2];
            let pair_y = (ly as u32) < (TILE_SIZE - 1) as u32;
            let row_y_mask = 0xFu32
                & if qy < y0 { !0b0011 } else { 0xFu32 }
                & if qy + 1 >= y1 { !0b1100 } else { 0xFu32 };
            let row_interior = row_y_mask == 0xF;
            let row_skip = if skip_blocks != 0 && (ly & 7) != 7 {
                let by = ((ly as u32) >> 3) & 3;
                (skip_blocks >> (by << 2)) & 0xF
            } else {
                0
            };
            let ea0 = self.zless.ea[0];
            let ea1 = self.zless.ea[1];
            let ea2 = self.zless.ea[2];
            let eth0 = self.zless.eth[0];
            let eth1 = self.zless.eth[1];
            let eth2 = self.zless.eth[2];
            let two = Lane4::splat_f32(2.0);
            let depth_row = ((ly as u32) & (TILE_SIZE as u32 - 1)) << 5;
            let mut qx = x_start;
            while qx < x1 {
                let lx = qx - tile.x;
                // A quad on a block boundary spans two bounds, so only skip whole quads.
                if row_skip != 0 && (lx & 7) != 7 && row_skip & (1 << ((lx >> 3) & 3)) != 0 {
                    #[cfg(test)]
                    if let Some(cache) = self.cache.as_mut() {
                        cache.hiz_skips += 1;
                    }
                    qx += 2;
                    continue;
                }
                let pair_ok = qx + 2 < x1 && pair_y && (lx as u32) <= (TILE_SIZE - 4) as u32;
                if pair_ok {
                    let lxb = lx + 2;
                    let skip_b =
                        row_skip != 0 && (lxb & 7) != 7 && row_skip & (1 << ((lxb >> 3) & 3)) != 0;
                    if !skip_b {
                        let interior = row_interior && qx >= x_int0 && qx + 2 < x_int1;
                        let depth_idx = depth_row | ((lx as u32) & (TILE_SIZE as u32 - 1));
                        if !COVERED && CACHED {
                            let xs_a = quad_xs(qx, &self.zless);
                            let xs_b = xs_a.add(two);
                            let e0a = lane_mul_add(xs_a, ea0, ey0);
                            let e1a = lane_mul_add(xs_a, ea1, ey1);
                            let e2a = lane_mul_add(xs_a, ea2, ey2);
                            let mut cov_a =
                                e0a.ge(eth0).and(e1a.ge(eth1)).and(e2a.ge(eth2)).bitmask();
                            if !interior && cov_a != 0 {
                                if qx < x0 {
                                    cov_a &= !0b0101;
                                }
                                if qx + 1 >= x1 {
                                    cov_a &= !0b1010;
                                }
                                cov_a &= row_y_mask;
                            }
                            let e0b = lane_mul_add(xs_b, ea0, ey0);
                            let e1b = lane_mul_add(xs_b, ea1, ey1);
                            let e2b = lane_mul_add(xs_b, ea2, ey2);
                            let mut cov_b =
                                e0b.ge(eth0).and(e1b.ge(eth1)).and(e2b.ge(eth2)).bitmask();
                            if !interior && cov_b != 0 {
                                let qxb = qx + 2;
                                if qxb < x0 {
                                    cov_b &= !0b0101;
                                }
                                if qxb + 1 >= x1 {
                                    cov_b &= !0b1010;
                                }
                                cov_b &= row_y_mask;
                            }
                            if cov_a != 0 || cov_b != 0 {
                                self.zless_commit_pair_cached::<LEQUAL, VRS>(
                                    tri,
                                    qx,
                                    qy,
                                    depth_idx as usize,
                                    e0a,
                                    e2a,
                                    cov_a,
                                    e0b,
                                    e2b,
                                    cov_b,
                                    src,
                                );
                            }
                        } else {
                            let bounds = row_y_mask | (u32::from(interior) << 4);
                            self.zless_quad_pair::<LEQUAL, COVERED, VRS, CACHED, false>(
                                tri,
                                qx,
                                qy,
                                depth_idx as usize,
                                bounds,
                                src,
                            );
                        }
                        qx += 4;
                        continue;
                    }
                }
                let interior = row_interior && qx >= x_int0 && qx < x_int1;
                let depth_idx = depth_row | ((lx as u32) & (TILE_SIZE as u32 - 1));
                self.zless_quad::<LEQUAL, COVERED, VRS, CACHED>(
                    tri, qx, qy, depth_idx, interior, src,
                );
                qx += 2;
            }
            qy += 2;
        }
        self.finish_staged_vrs(tri);
        self.tighten_hiz(tri);
    }

    /// Blocks whose stored `max_z` proves every sample behind them fails the depth test.
    #[inline(always)]
    pub(super) fn hiz_skip_mask<const LEQUAL: bool>(&self, tri: &PreparedTri) -> u16 {
        let Some(cache) = self.cache.as_ref() else {
            return 0;
        };
        if !cache.hiz_valid {
            return 0;
        }
        let mut min_z = tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias;
        if !min_z.is_finite() {
            return 0;
        }
        min_z = min_z.clamp(0.0, 1.0);
        let zl = Lane4::splat_f32(min_z);
        let mut mask = 0u16;
        for (i, block) in cache.hiz_max.as_chunks::<4>().0.iter().enumerate() {
            let max_z = Lane4::from_f32s(block[0], block[1], block[2], block[3]);
            let reject = if LEQUAL { zl.gt(max_z) } else { zl.ge(max_z) };
            mask |= ((reject.bitmask() & 0xF) as u16) << (i * 4);
        }
        mask
    }

    /// `hiz_skip_mask` monomorphized on the draw's depth func, for callers that are not
    /// themselves const-generic.
    #[inline(always)]
    pub(super) fn hiz_skip_mask_any(&self, tri: &PreparedTri) -> u16 {
        if self.lequal {
            self.hiz_skip_mask::<true>(tri)
        } else {
            self.hiz_skip_mask::<false>(tri)
        }
    }

    /// Folds this triangle's writes into the tile's running per-block coverage. A block whose
    /// pixels every triangle together overwrote is bounded by the highest depth any of them
    /// stored, so the running max stays a valid bound even after a later, nearer triangle.
    pub(super) fn tighten_hiz(&mut self, tri: &PreparedTri) {
        let blocks = core::mem::take(&mut self.hiz.tri_blocks);
        if !self.hiz_track || blocks == 0 {
            return;
        }
        let finite = tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite();
        let Some(cache) = self.cache.as_mut() else {
            return;
        };
        if !finite {
            // A non-finite depth is stored as 1.0, which can exceed any bound this draw
            // inherited, so the tile must never be persisted from this state.
            self.hiz.tainted = true;
            cache.hiz_valid = false;
            return;
        }
        if !cache.hiz_valid {
            return;
        }
        let max_z = (tri.z[0].max(tri.z[1]).max(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
        let mut m = blocks;
        while m != 0 {
            let b = (m.trailing_zeros() as usize) & 15;
            m &= m - 1;
            if max_z > self.hiz.written_z[b] {
                self.hiz.written_z[b] = max_z;
            }
            if self.hiz.written[b] == u64::MAX {
                cache.hiz_max[b] = cache.hiz_max[b].min(self.hiz.written_z[b]);
            }
        }
    }

    /// One quad of the early-Z walk: coverage from the fill rules (or the caller's proof),
    /// the clipped-box mask, the pending-quad flush, then `w`, `z`, the early-Z compare and
    /// the queue. The sample point is rebuilt after the flush so no vector spans the call.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_quad<
        const LEQUAL: bool,
        const COVERED: bool,
        const VRS: bool,
        const CACHED: bool,
    >(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        depth_idx: u32,
        interior: bool,
        src: &[f32],
    ) {
        if COVERED {
            let mut cov_bits = 0xF;
            if !interior {
                let (bx0, by0, bx1, by1) =
                    (self.zless.x0, self.zless.y0, self.zless.x1, self.zless.y1);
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
                    if cov_bits == 0 {
                        return;
                    }
                }
            }
            // Coverage needs no edge values, so the same-pixel flush runs before any vector.
            if self.batch.multi_tri && self.zless_pending_has_quad::<VRS>(qx, qy) {
                self.finish_staged_vrs(tri);
                self.flush();
            }
            let xs = quad_xs(qx, &self.zless);
            let inv_area = self.zless.inv_area;
            let w2 = lane_mul_add(xs, self.zless.ea[0], self.zless.ey[0]).mul(inv_area);
            let w1 = lane_mul_add(xs, self.zless.ea[2], self.zless.ey[2]).mul(inv_area);
            let cur = if CACHED {
                let Some(cache) = self.cache.as_ref() else {
                    return;
                };
                if interior {
                    load_depth_quad_tile_interior(cache, depth_idx as usize)
                } else {
                    load_depth_quad_tile_edge(cache, depth_idx)
                }
            } else {
                self.zless_depth_quad_nocache(qx, qy, interior)
            };
            self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
            return;
        }
        let xs = quad_xs(qx, &self.zless);
        let e0 = lane_mul_add(xs, self.zless.ea[0], self.zless.ey[0]);
        let e1 = lane_mul_add(xs, self.zless.ea[1], self.zless.ey[1]);
        let e2 = lane_mul_add(xs, self.zless.ea[2], self.zless.ey[2]);
        let mut cov_bits = e0
            .ge(self.zless.eth[0])
            .and(e1.ge(self.zless.eth[1]))
            .and(e2.ge(self.zless.eth[2]))
            .bitmask();
        if cov_bits == 0 {
            return;
        }
        if !interior {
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
                if cov_bits == 0 {
                    return;
                }
            }
        }
        if self.batch.multi_tri && self.zless_pending_has_quad::<VRS>(qx, qy) {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let inv_area = self.zless.inv_area;
        let w2 = e0.mul(inv_area);
        let w1 = e2.mul(inv_area);
        let cur = if CACHED {
            let Some(cache) = self.cache.as_ref() else {
                return;
            };
            if interior {
                load_depth_quad_tile_interior(cache, depth_idx as usize)
            } else {
                load_depth_quad_tile_edge(cache, depth_idx)
            }
        } else {
            self.zless_depth_quad_nocache(qx, qy, interior)
        };
        self.zless_queue_quad::<LEQUAL, VRS>(tri, qx, qy, w1, w2, cov_bits, cur, src);
    }

    /// Queues one covered quad whose depth quad `cur` is already loaded.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_queue_quad<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1: Lane4,
        w2: Lane4,
        cov_bits: u32,
        cur: Lane4,
        src: &[f32],
    ) {
        let z = zless_depth_biased(&self.zless.zc, w1, w2, self.zless.bias);
        let zl = z.max(Lane4::zero()).min(Lane4::splat_f32(1.0));
        let pass = if LEQUAL { zl.le(cur) } else { zl.lt(cur) };
        let ok_bits = cov_bits & pass.bitmask();
        if ok_bits == 0 {
            return;
        }
        if VRS {
            self.push_vrs_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        } else {
            self.queue_fine_quad(tri, qx, qy, cov_bits, ok_bits, w1, w2, z, src);
        }
    }

    /// Queues two adjacent early-Z quads, sharing the per-triangle depth constants.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_queue_pair<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        w1a: Lane4,
        w2a: Lane4,
        cov_a: u32,
        cur_a: Lane4,
        w1b: Lane4,
        w2b: Lane4,
        cov_b: u32,
        cur_b: Lane4,
        src: &[f32],
    ) {
        let zc = self.zless.zc;
        let bias = self.zless.bias;
        let za = zless_depth_lane(&zc, w1a, w2a);
        let zb = zless_depth_lane(&zc, w1b, w2b);
        let (za, zb) = if bias != 0.0 {
            let b = Lane4::splat_f32(bias);
            (za.add(b), zb.add(b))
        } else {
            (za, zb)
        };
        let zero = Lane4::zero();
        let one = Lane4::splat_f32(1.0);
        let zla = za.max(zero).min(one);
        let zlb = zb.max(zero).min(one);
        let ok_a = cov_a & if LEQUAL { zla.le(cur_a) } else { zla.lt(cur_a) }.bitmask();
        let ok_b = cov_b & if LEQUAL { zlb.le(cur_b) } else { zlb.lt(cur_b) }.bitmask();
        if ok_a != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            } else {
                self.queue_fine_quad(tri, qx, qy, cov_a, ok_a, w1a, w2a, za, src);
            }
        }
        if ok_b != 0 {
            if VRS {
                self.push_vrs_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            } else {
                self.queue_fine_quad(tri, qx + 2, qy, cov_b, ok_b, w1b, w2b, zb, src);
            }
        }
    }

    /// Two horizontally adjacent early-Z quads sharing one pair of contiguous row loads.
    /// `WIDE` keeps the wide-box monomorphization distinct so the small-box one stays
    /// eligible for inlining.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn zless_quad_pair<
        const LEQUAL: bool,
        const COVERED: bool,
        const VRS: bool,
        const CACHED: bool,
        const WIDE: bool,
    >(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        depth_idx: usize,
        bounds: u32,
        src: &[f32],
    ) {
        let qxb = qx + 2;
        let row_y_mask = bounds & 0xF;
        let interior = bounds & 0x10 != 0;
        if COVERED {
            let (mut cov_a, mut cov_b) = (0xFu32, 0xFu32);
            if !interior {
                let (bx0, bx1) = (self.zless.x0, self.zless.x1);
                let mut mask_a = row_y_mask;
                let mut mask_b = row_y_mask;
                if qx < bx0 {
                    mask_a &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    mask_a &= !0b1010;
                }
                if qxb < bx0 {
                    mask_b &= !0b0101;
                }
                if qxb + 1 >= bx1 {
                    mask_b &= !0b1010;
                }
                cov_a &= mask_a;
                cov_b &= mask_b;
                if cov_a == 0 && cov_b == 0 {
                    return;
                }
            }
            if self.batch.multi_tri && self.zless_pending_has_pair::<VRS>(qx, qxb, qy, cov_a, cov_b)
            {
                self.finish_staged_vrs(tri);
                self.flush();
            }
            let (cur_a, cur_b) = if CACHED {
                let Some(cache) = self.cache.as_ref() else {
                    return;
                };
                load_depth_pair_tile(cache, depth_idx)
            } else {
                self.zless_depth_pair_nocache(qx, qy, interior)
            };
            let xs_a = quad_xs(qx, &self.zless);
            let xs_b = xs_a.add(Lane4::splat_f32(2.0));
            let inv_area = self.zless.inv_area;
            let ea0 = self.zless.ea[0];
            let ey0 = self.zless.ey[0];
            let ea2 = self.zless.ea[2];
            let ey2 = self.zless.ey[2];
            let w2a = lane_mul_add(xs_a, ea0, ey0).mul(inv_area);
            let w1a = lane_mul_add(xs_a, ea2, ey2).mul(inv_area);
            let w2b = lane_mul_add(xs_b, ea0, ey0).mul(inv_area);
            let w1b = lane_mul_add(xs_b, ea2, ey2).mul(inv_area);
            self.zless_queue_pair::<LEQUAL, VRS>(
                tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
            );
            return;
        }
        let (bx0, bx1) = if interior {
            (0, 0)
        } else {
            (self.zless.x0, self.zless.x1)
        };
        let xs_a = quad_xs(qx, &self.zless);
        let xs_b = xs_a.add(Lane4::splat_f32(2.0));
        let e0a = lane_mul_add(xs_a, self.zless.ea[0], self.zless.ey[0]);
        let e1a = lane_mul_add(xs_a, self.zless.ea[1], self.zless.ey[1]);
        let e2a = lane_mul_add(xs_a, self.zless.ea[2], self.zless.ey[2]);
        let mut cov_a = e0a
            .ge(self.zless.eth[0])
            .and(e1a.ge(self.zless.eth[1]))
            .and(e2a.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_a != 0 {
            // The wide copy applies the row mask in another order so LLVM keeps it distinct
            // from the small-box monomorphization.
            if WIDE {
                cov_a &= row_y_mask;
                if qx < bx0 {
                    cov_a &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_a &= !0b1010;
                }
            } else {
                if qx < bx0 {
                    cov_a &= !0b0101;
                }
                if qx + 1 >= bx1 {
                    cov_a &= !0b1010;
                }
                cov_a &= row_y_mask;
            }
        }
        let e0b = lane_mul_add(xs_b, self.zless.ea[0], self.zless.ey[0]);
        let e1b = lane_mul_add(xs_b, self.zless.ea[1], self.zless.ey[1]);
        let e2b = lane_mul_add(xs_b, self.zless.ea[2], self.zless.ey[2]);
        let mut cov_b = e0b
            .ge(self.zless.eth[0])
            .and(e1b.ge(self.zless.eth[1]))
            .and(e2b.ge(self.zless.eth[2]))
            .bitmask();
        if !interior && cov_b != 0 {
            if qxb < bx0 {
                cov_b &= !0b0101;
            }
            if qxb + 1 >= bx1 {
                cov_b &= !0b1010;
            }
            cov_b &= row_y_mask;
        }
        if cov_a == 0 && cov_b == 0 {
            return;
        }
        if self.batch.multi_tri && self.zless_pending_has_pair::<VRS>(qx, qxb, qy, cov_a, cov_b) {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let (cur_a, cur_b) = if CACHED {
            let Some(cache) = self.cache.as_ref() else {
                return;
            };
            load_depth_pair_tile(cache, depth_idx)
        } else {
            self.zless_depth_pair_nocache(qx, qy, interior)
        };
        let inv_area = self.zless.inv_area;
        let w2a = e0a.mul(inv_area);
        let w1a = e2a.mul(inv_area);
        let w2b = e0b.mul(inv_area);
        let w1b = e2b.mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }

    /// Commits a covered cached quad pair whose edges were evaluated in the span loop.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn zless_commit_pair_cached<const LEQUAL: bool, const VRS: bool>(
        &mut self,
        tri: &PreparedTri,
        qx: i32,
        qy: i32,
        depth_idx: usize,
        e0a: Lane4,
        e2a: Lane4,
        cov_a: u32,
        e0b: Lane4,
        e2b: Lane4,
        cov_b: u32,
        src: &[f32],
    ) {
        if self.batch.multi_tri && self.zless_pending_has_pair::<VRS>(qx, qx + 2, qy, cov_a, cov_b)
        {
            self.finish_staged_vrs(tri);
            self.flush();
        }
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let (cur_a, cur_b) = load_depth_pair_tile(cache, depth_idx);
        let inv_area = self.zless.inv_area;
        let w2a = e0a.mul(inv_area);
        let w1a = e2a.mul(inv_area);
        let w2b = e0b.mul(inv_area);
        let w1b = e2b.mul(inv_area);
        self.zless_queue_pair::<LEQUAL, VRS>(
            tri, qx, qy, w1a, w2a, cov_a, cur_a, w1b, w2b, cov_b, cur_b, src,
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds a prepared triangle normalized to positive screen area like the binner.
    pub(crate) fn prep_tri(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2]) -> PreparedTri {
        let area = (p1[0] as f64 - p0[0] as f64) * (p2[1] as f64 - p0[1] as f64)
            - (p1[1] as f64 - p0[1] as f64) * (p2[0] as f64 - p0[0] as f64);
        assert!(area != 0.0, "degenerate test triangle");
        let (p1, p2) = if area > 0.0 { (p1, p2) } else { (p2, p1) };
        PreparedTri {
            pos: [p0, p1, p2],
            z: [0.0; 3],
            inv_w: [1.0; 3],
            inv_area: (1.0 / area.abs()) as f32,
            depth_bias: 0.0,
            min: [0, 0],
            max: [0, 0],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base: 0,
        }
    }

    /// Coverage bits of one 2x2 quad using the rasterizer's lane evaluation order.
    fn quad_cov_bits(tri: &PreparedTri, qx: i32, qy: i32) -> u32 {
        let xs = Lane4::splat_f32(qx as f32).add(Lane4::from_f32s(0.5, 1.5, 0.5, 1.5));
        let ys = Lane4::splat_f32(qy as f32).add(Lane4::from_f32s(0.5, 0.5, 1.5, 1.5));
        let mut bits = 0xFu32;
        for edge in tri.edges() {
            let e = xs.mul(Lane4::splat_f32(edge.a)).add(
                ys.mul(Lane4::splat_f32(edge.b))
                    .add(Lane4::splat_f32(edge.c)),
            );
            let th = if edge.top_left {
                0.0
            } else {
                f32::from_bits(1)
            };
            bits &= e.ge(Lane4::splat_f32(th)).bitmask();
        }
        bits
    }

    /// Applies the clipped-box lane mask to one quad's coverage bits.
    fn mask_bounds(mut cov: u32, qx: i32, qy: i32, x0: i32, y0: i32, x1: i32, y1: i32) -> u32 {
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

    /// Walks a clipped box either over the full AABB or with analytic row spans.
    /// Returns the covered-pixel map and the number of quad or super-quad visits.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn walk_box(
        tri: &PreparedTri,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        step: i32,
        dy: i32,
        analytic: bool,
    ) -> (Vec<u8>, usize) {
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        let mut pix = vec![0u8; w * h];
        let ctx = tri_row_ctx(tri, x0, y0, x1, y1);
        let x_start = x0 & !(step - 1);
        let x_int0 = (x0 + 1) & !(step - 1);
        let x_int1 = x1 - (step - 1);
        let mut visited = 0usize;
        let mut y = y0 & !(step - 1);
        while y < y1 {
            let (span0, span1, full0, full1) = if analytic {
                let packed = tri_row_span(&ctx, y, dy, x_start, step);
                let span0 = x_start + (packed as u16 as i32);
                let span1 = x_start + ((packed >> 16) as u16 as i32);
                let full0 = x_start + ((packed >> 32) as u16 as i32);
                let full1 = x_start + ((packed >> 48) as u16 as i32);
                assert!(span0 >= x_start && span1 <= x1);
                assert!((span0 - x_start) % step == 0);
                assert!(full0 == full1 || (full0 >= span0 && full1 <= span1));
                (span0, span1, full0, full1)
            } else {
                (x_start, x1, 0, 0)
            };
            let mut x = span0;
            while x < span1 {
                visited += 1;
                let full = full0 < full1 && x >= full0 && x < full1;
                let row_interior = y >= y0 && y + step <= y1;
                if step == 4 {
                    let interior = x >= x0 && x + 4 <= x1 && row_interior;
                    let sub_full = full && interior;
                    for si in 0..4 {
                        let qx = x + (si & 1) * 2;
                        let qy = y + (si >> 1) * 2;
                        let raw = quad_cov_bits(tri, qx, qy);
                        if full {
                            assert_eq!(raw, 0xF, "full super-quad {x},{y} sub {qx},{qy}");
                        }
                        let cov = if sub_full {
                            0xF
                        } else {
                            mask_bounds(raw, qx, qy, x0, y0, x1, y1)
                        };
                        for li in 0..4u32 {
                            if cov & (1 << li) == 0 {
                                continue;
                            }
                            let px = qx + (li as i32 & 1);
                            let py = qy + (li as i32 >> 1);
                            if px >= x0 && px < x1 && py >= y0 && py < y1 {
                                pix[(py - y0) as usize * w + (px - x0) as usize] = 1;
                            }
                        }
                    }
                } else {
                    let interior = row_interior && x >= x_int0 && x < x_int1;
                    let raw = quad_cov_bits(tri, x, y);
                    if full {
                        assert_eq!(raw, 0xF, "full quad {x},{y}");
                    }
                    let cov = if full && interior {
                        0xF
                    } else {
                        mask_bounds(raw, x, y, x0, y0, x1, y1)
                    };
                    for li in 0..4u32 {
                        if cov & (1 << li) == 0 {
                            continue;
                        }
                        let px = x + (li as i32 & 1);
                        let py = y + (li as i32 >> 1);
                        if px >= x0 && px < x1 && py >= y0 && py < y1 {
                            pix[(py - y0) as usize * w + (px - x0) as usize] = 1;
                        }
                    }
                }
                x += step;
            }
            y += step;
        }
        (pix, visited)
    }

    /// Asserts analytic spans visit a subset of full-AABB quads and paint identical pixels.
    fn assert_box_parity(tri: &PreparedTri, x0: i32, y0: i32, x1: i32, y1: i32) -> (usize, usize) {
        let mut counts = (0, 0);
        for (step, dy) in [(2, 1), (4, 3)] {
            let (want, full) = walk_box(tri, x0, y0, x1, y1, step, dy, false);
            let (got, span) = walk_box(tri, x0, y0, x1, y1, step, dy, true);
            assert_eq!(
                got, want,
                "pixel diff for step {step} box {x0},{y0},{x1},{y1}"
            );
            assert!(span <= full, "span walk visited more quads than full AABB");
            counts = (counts.0 + span, counts.1 + full);
        }
        counts
    }

    type ShapeCase = ([[f32; 2]; 3], (i32, i32, i32, i32));

    #[test]
    pub(super) fn analytic_spans_match_full_aabb_for_shape_families() {
        let shapes: &[ShapeCase] = &[
            ([[2.0, 0.0], [8.0, 30.0], [1.0, 32.0]], (0, 0, 32, 32)),
            ([[-4.0, 12.0], [38.0, 13.0], [18.0, 15.0]], (0, 0, 32, 32)),
            ([[2.0, 4.5], [30.0, 4.5], [16.0, 28.0]], (0, 0, 32, 32)),
            ([[2.0, 4.0], [30.0, 4.0], [16.0, 28.0]], (0, 0, 32, 32)),
            ([[5.2, 5.2], [5.6, 5.3], [5.3, 5.9]], (0, 0, 32, 32)),
            (
                [[5.5, 5.5], [5.5001, 5.5001], [5.4999, 5.5002]],
                (0, 0, 32, 32),
            ),
            (
                [[-1000.0, -1000.0], [1000.0, -900.0], [-900.0, 1000.0]],
                (0, 0, 32, 32),
            ),
            ([[1.0, 1.0], [31.0, 3.0], [5.0, 31.0]], (1, 3, 29, 31)),
            ([[0.0, 0.0], [32.0, 0.0], [0.0, 32.0]], (0, 0, 32, 32)),
            (
                [[-32.0, -32.0], [64.0, -32.0], [-32.0, 64.0]],
                (0, 0, 32, 32),
            ),
        ];
        for &(pts, (x0, y0, x1, y1)) in shapes {
            let tri = prep_tri(pts[0], pts[1], pts[2]);
            assert_box_parity(&tri, x0, y0, x1, y1);
            let reversed = prep_tri(pts[0], pts[2], pts[1]);
            assert_eq!(reversed.pos, tri.pos, "winding normalization differs");
            assert_box_parity(&reversed, x0, y0, x1, y1);
        }
    }

    #[test]
    pub(super) fn diagonal_triangle_visits_strictly_fewer_quads() {
        let tri = prep_tri([0.0, 0.0], [32.0, 0.0], [0.0, 32.0]);
        let (span, full) = assert_box_parity(&tri, 0, 0, 32, 32);
        let (_, full2) = walk_box(&tri, 0, 0, 32, 32, 2, 1, false);
        let (_, span2) = walk_box(&tri, 0, 0, 32, 32, 2, 1, true);
        let (_, full4) = walk_box(&tri, 0, 0, 32, 32, 4, 3, false);
        let (_, span4) = walk_box(&tri, 0, 0, 32, 32, 4, 3, true);
        println!("diagonal spans: 2px {span2}/{full2}, 4px {span4}/{full4}, total {span}/{full}");
        assert!(
            span < full * 3 / 4,
            "diagonal span visits {span} of {full} quads"
        );
    }

    #[test]
    pub(super) fn analytic_spans_match_full_aabb_on_random_triangles() {
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = |lo: f32, span: f32| -> f32 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let unit = ((seed >> 40) as u32) as f32 / 16_777_216.0;
            lo + unit * span
        };
        let boxes = [(0, 0, 32, 32), (1, 3, 29, 31), (-2, -1, 30, 33)];
        for i in 0..600 {
            let mut pts = [[0.0f32; 2]; 3];
            for p in &mut pts {
                for c in p.iter_mut() {
                    let v = rnd(-24.0, 80.0);
                    *c = if i % 4 == 0 {
                        (v * 2.0).round() * 0.5
                    } else if i % 7 == 0 {
                        v.round()
                    } else {
                        v
                    };
                }
            }
            let area = (pts[1][0] as f64 - pts[0][0] as f64)
                * (pts[2][1] as f64 - pts[0][1] as f64)
                - (pts[1][1] as f64 - pts[0][1] as f64) * (pts[2][0] as f64 - pts[0][0] as f64);
            if !area.is_finite() || area.abs() < 1e-4 {
                continue;
            }
            let tri = prep_tri(pts[0], pts[1], pts[2]);
            let (x0, y0, x1, y1) = boxes[i % boxes.len()];
            assert_box_parity(&tri, x0, y0, x1, y1);
        }
    }

    #[test]
    pub(super) fn overflowing_edges_fall_back_to_full_aabb() {
        let tri = prep_tri([-1e19, -1e19], [1e19, -0.5e19], [-0.5e19, 1e19]);
        let ctx = tri_row_ctx(&tri, 0, 0, 32, 32);
        let packed = tri_row_span(&ctx, 0, 1, 0, 2);
        assert_eq!(packed, pack_row_span(0, 0, 32, 0, 0));
        assert_box_parity(&tri, 0, 0, 32, 32);
    }

    #[test]
    pub(super) fn small_clipped_boxes_take_fast_unclipped_aabb_walk() {
        assert!(!zless_use_row_spans(0, 0, 12, 10));
        assert!(!zless_use_row_spans(0, 0, 15, 12));
        assert!(!zless_use_row_spans(0, 0, 16, 11));
        assert!(zless_use_row_spans(0, 0, 16, 12));
        assert!(zless_use_row_spans(0, 0, 32, 32));
        let boxes = [(0, 0, 12, 10), (2, 1, 14, 11), (0, 0, 10, 10)];
        for (x0, y0, x1, y1) in boxes {
            assert!(x1 - x0 <= 12 && y1 - y0 <= 10);
            let tri = prep_tri(
                [x0 as f32, y0 as f32],
                [x1 as f32, y0 as f32],
                [x0 as f32, y1 as f32],
            );
            for (step, dy) in [(2, 1), (4, 3)] {
                let use_spans = if step == 4 {
                    super::super::vrs_walk::vrs_use_row_spans(x0, y0, x1, y1)
                } else {
                    zless_use_row_spans(x0, y0, x1, y1)
                };
                assert!(!use_spans);
                let (want, full) = walk_box(&tri, x0, y0, x1, y1, step, dy, false);
                let (got, span) = walk_box(&tri, x0, y0, x1, y1, step, dy, true);
                let (gated, gated_visits) = walk_box(&tri, x0, y0, x1, y1, step, dy, use_spans);
                assert_eq!(got, want, "small box pixel diff {x0},{y0},{x1},{y1}");
                assert_eq!(gated, want, "gated small box pixel diff");
                assert_eq!(gated_visits, full, "small box must walk the full AABB");
                assert!(span < full, "analytic reference must prune the small box");
            }
        }
    }
}
