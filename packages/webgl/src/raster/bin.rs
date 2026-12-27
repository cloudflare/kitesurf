// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Per-nibble lane masks: `NIBBLE_MASKS[n][i]` is all-ones when bit `i` of `n` is set.
pub(super) static NIBBLE_MASKS: [[u32; 4]; 16] = {
    let mut table = [[0u32; 4]; 16];
    let mut n = 0usize;
    while n < 16 {
        let mut i = 0usize;
        while i < 4 {
            table[n][i] = 0u32.wrapping_sub(((n >> i) & 1) as u32);
            i += 1;
        }
        n += 1;
    }
    table
};

/// Builds a 16-lane mask from a bitmask where bit `n` is lane `n`.
pub(super) fn mask16(bits: u32) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::from_bits(NIBBLE_MASKS[((bits >> (q * 4)) & 0xF) as usize])
    }))
}

/// Converts a 16-lane `Lane16` survivor mask into a 16-bit bitmask gated by `cov`.
pub(super) fn alive_bitmask(cov: u32, alive: Lane16) -> u32 {
    let bits = alive.0[0].bitmask()
        | (alive.0[1].bitmask() << 4)
        | (alive.0[2].bitmask() << 8)
        | (alive.0[3].bitmask() << 12);
    cov & bits
}

/// Grows `vec` to `need` elements without letting its capacity pass `cap`.
pub(super) fn reserve_within<T>(vec: &mut Vec<T>, need: usize, cap: usize) -> bool {
    if need > cap {
        return false;
    }
    if need <= vec.capacity() {
        return true;
    }
    let target = vec.capacity().saturating_mul(2).max(need).min(cap);
    vec.try_reserve_exact(target - vec.len()).is_ok()
}

/// Conservative edge margin below zero that still rejects a tile as empty.
const TILE_REJECT_EPS: f32 = 1e-4;

/// Tile footprint of one prepared triangle plus the edge data the scatter pass needs
/// to drop empty tiles. Bounds and clip origin fit in 12 bytes for 4096-wide targets;
/// `pos` is `NaN` for a rect that bins its whole AABB.
#[derive(Clone, Copy)]
pub(super) struct TileRange {
    bounds: [u8; 4],
    origin: [u16; 2],
    pos: [[f32; 2]; 3],
}

impl TileRange {
    fn new(
        tx0: i32,
        ty0: i32,
        tx1: i32,
        ty1: i32,
        origin: [i32; 2],
        pos: Option<[[f32; 2]; 3]>,
    ) -> Self {
        debug_assert!((0..=255).contains(&tx0) && (0..=255).contains(&ty0));
        debug_assert!((0..=255).contains(&tx1) && (0..=255).contains(&ty1));
        debug_assert!((0..=u16::MAX as i32).contains(&origin[0]));
        debug_assert!((0..=u16::MAX as i32).contains(&origin[1]));
        Self {
            bounds: [tx0 as u8, ty0 as u8, tx1 as u8, ty1 as u8],
            origin: [origin[0] as u16, origin[1] as u16],
            pos: pos.unwrap_or([[f32::NAN, 0.0]; 3]),
        }
    }

    fn tile_bounds(&self) -> [i32; 4] {
        [
            i32::from(self.bounds[0]),
            i32::from(self.bounds[1]),
            i32::from(self.bounds[2]),
            i32::from(self.bounds[3]),
        ]
    }

    fn tile_origin(&self) -> [i32; 2] {
        [i32::from(self.origin[0]), i32::from(self.origin[1])]
    }

    /// True when the scatter pass runs the per-tile edge rejection for this range.
    fn rejects(&self) -> bool {
        let [tx0, ty0, tx1, ty1] = self.tile_bounds();
        (tx1 - tx0) + (ty1 - ty0) >= 2 && !self.pos[0][0].is_nan()
    }
}

/// Edge planes `a*x + b*y + c` of the stored normalized triangle vertices, matching
/// `PreparedTri::edge` bit for bit, plus the most positive tile corner per edge.
#[derive(Clone, Copy)]
struct RejectEdge {
    a: f32,
    b: f32,
    c: f32,
    px: i32,
    py: i32,
}

/// Builds the edge planes and corner offsets used to reject empty tiles.
fn reject_edges(pos: [[f32; 2]; 3]) -> [RejectEdge; 3] {
    core::array::from_fn(|i| {
        let p = pos[i];
        let q = pos[(i + 1) % 3];
        let a = p[1] - q[1];
        let b = q[0] - p[0];
        RejectEdge {
            a,
            b,
            c: p[0] * q[1] - q[0] * p[1],
            px: if a >= 0.0 { TILE_SIZE - 1 } else { 0 },
            py: if b >= 0.0 { TILE_SIZE - 1 } else { 0 },
        }
    })
}

/// True when no edge rejects the tile, evaluating each edge at its most positive
/// corner pixel centre with the rasterizer's own arithmetic and rounding order.
fn tile_passes(edges: &[RejectEdge; 3], ox: i32, oy: i32, tx: i32, ty: i32) -> bool {
    for edge in edges {
        let x = (ox + tx * TILE_SIZE + edge.px) as f32 + 0.5;
        let y = (oy + ty * TILE_SIZE + edge.py) as f32 + 0.5;
        let by = edge.b * y;
        let ey = by + edge.c;
        let ax = edge.a * x;
        let e = ax + ey;
        if e < -TILE_REJECT_EPS {
            return false;
        }
    }
    true
}

/// Calls `f` with each in-range tile row of `[tx0, tx1] x [ty0, ty1]`, its tile row
/// index, and the tile column of the row slice's first entry.
fn for_each_bin_row<T>(
    data: &mut [T],
    tiles_x: i32,
    tx0: i32,
    tx1: i32,
    ty0: i32,
    ty1: i32,
    mut f: impl FnMut(&mut [T], i32, i32),
) {
    let span = (tx1 - tx0 + 1) as usize;
    for ty in ty0..=ty1 {
        let Ok(start) = usize::try_from(ty * tiles_x + tx0) else {
            continue;
        };
        let end = start.saturating_add(span).min(data.len());
        let Some(row) = data.get_mut(start..end) else {
            continue;
        };
        f(row, ty, tx0);
    }
}

/// Adds one to the bin count of every non-rejected tile in `range`.
fn count_tri_bins_reject(bin_counts: &mut [u32], tiles_x: i32, range: &TileRange) {
    let [tx0, ty0, tx1, ty1] = range.tile_bounds();
    let edges = reject_edges(range.pos);
    let [ox, oy] = range.tile_origin();
    for_each_bin_row(bin_counts, tiles_x, tx0, tx1, ty0, ty1, |row, ty, tx0| {
        for (offset, count) in row.iter_mut().enumerate() {
            if tile_passes(&edges, ox, oy, tx0 + offset as i32, ty) {
                *count += 1;
            }
        }
    });
}

/// Maps an `f32` to a `u32` whose unsigned order matches `f32::total_cmp`.
#[inline]
pub(super) fn f32_sort_key(v: f32) -> u32 {
    let b = v.to_bits();
    let mask = if (b as i32) < 0 {
        u32::MAX
    } else {
        0x8000_0000
    };
    b ^ mask
}

/// Adds one to the bin count of every tile in `[tx0, tx1] x [ty0, ty1]`.
#[inline(never)]
pub(super) fn count_tri_bins(
    bin_counts: &mut [u32],
    tiles_x: i32,
    tx0: i32,
    ty0: i32,
    tx1: i32,
    ty1: i32,
) {
    for_each_bin_row(bin_counts, tiles_x, tx0, tx1, ty0, ty1, |row, _, _| {
        for count in row {
            *count += 1;
        }
    });
}

/// Scatters one triangle index into every non-rejected tile bin in its range.
pub(super) fn scatter_tri_bins(
    bin_cursor: &mut [u32],
    bin_tris: &mut [u32],
    tiles_x: i32,
    tri: u32,
    range: TileRange,
) {
    let [tx0, ty0, tx1, ty1] = range.tile_bounds();
    if tx0 == tx1 && ty0 == ty1 {
        let Ok(tile) = usize::try_from(ty0 * tiles_x + tx0) else {
            return;
        };
        let Some(slot) = bin_cursor.get_mut(tile) else {
            return;
        };
        let at = *slot as usize;
        if let Some(dst) = bin_tris.get_mut(at) {
            *dst = tri;
            *slot += 1;
        }
        return;
    }
    let edges = if range.rejects() {
        Some(reject_edges(range.pos))
    } else {
        None
    };
    let [ox, oy] = range.tile_origin();
    for_each_bin_row(bin_cursor, tiles_x, tx0, tx1, ty0, ty1, |row, ty, tx0| {
        for (offset, slot) in row.iter_mut().enumerate() {
            let rejected = match &edges {
                Some(edges) => !tile_passes(edges, ox, oy, tx0 + offset as i32, ty),
                None => false,
            };
            if rejected {
                continue;
            }
            let at = *slot as usize;
            if let Some(dst) = bin_tris.get_mut(at) {
                *dst = tri;
                *slot += 1;
            }
        }
    });
}

/// Row `i` of a vertex stream, or `None` when the stream is shorter than that row.
#[inline]
fn vertex_row(vertices: &[f32], stride: usize, i: usize) -> Option<&[f32]> {
    let at = i.checked_mul(stride)?;
    vertices.get(at..at.checked_add(stride)?)
}

/// One triangle of a triangle strip, with the alternating swap that keeps winding.
fn strip_triangle(vertices: &[f32], stride: usize, j: usize) -> Option<(&[f32], &[f32], &[f32])> {
    let a = vertex_row(vertices, stride, j)?;
    let b = vertex_row(vertices, stride, j + 1)?;
    let c = vertex_row(vertices, stride, j + 2)?;
    Some(if j.is_multiple_of(2) {
        (a, b, c)
    } else {
        (b, a, c)
    })
}

/// One triangle of a triangle fan sharing the first vertex.
fn fan_triangle(vertices: &[f32], stride: usize, i: usize) -> Option<(&[f32], &[f32], &[f32])> {
    let a = vertex_row(vertices, stride, 0)?;
    let b = vertex_row(vertices, stride, i)?;
    let c = vertex_row(vertices, stride, i + 1)?;
    Some((a, b, c))
}

/// Number of triangles a primitive mode yields from a stream of `vertices`.
fn mode_tri_count(mode: PrimitiveMode, vertices: &[f32], stride: usize) -> usize {
    if stride == 0 {
        return 0;
    }
    match mode {
        PrimitiveMode::Triangles => vertices.len() / (stride * 3),
        PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan => {
            (vertices.len() / stride).saturating_sub(2)
        }
        _ => 0,
    }
}

/// Triangle `i` of a primitive mode, or `None` when the vertex stream ends short.
fn mode_tri(
    mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    i: usize,
) -> Option<(&[f32], &[f32], &[f32])> {
    match mode {
        PrimitiveMode::Triangles => {
            let at = i.checked_mul(3)?;
            let a = vertex_row(vertices, stride, at)?;
            let b = vertex_row(vertices, stride, at + 1)?;
            let c = vertex_row(vertices, stride, at + 2)?;
            Some((a, b, c))
        }
        PrimitiveMode::TriangleStrip => strip_triangle(vertices, stride, i),
        PrimitiveMode::TriangleFan => fan_triangle(vertices, stride, i + 1),
        _ => None,
    }
}

/// True when every vertex passes the near and far frustum plane tests.
fn tri_unclipped(a: &[f32], b: &[f32], c: &[f32]) -> bool {
    let aw = a.get(3).copied().unwrap_or(0.0);
    let bw = b.get(3).copied().unwrap_or(0.0);
    let cw = c.get(3).copied().unwrap_or(0.0);
    let az = a.get(2).copied().unwrap_or(0.0);
    let bz = b.get(2).copied().unwrap_or(0.0);
    let cz = c.get(2).copied().unwrap_or(0.0);
    aw >= MIN_CLIP_W
        && bw >= MIN_CLIP_W
        && cw >= MIN_CLIP_W
        && az + aw >= 0.0
        && bz + bw >= 0.0
        && cz + cw >= 0.0
        && az <= aw
        && bz <= bw
        && cz <= cw
}

/// Relative margin matching the draw-side frustum reject outcode.
const PROJ_REJECT_MARGIN: f32 = 1e-6;

/// Frustum half-space outcode of one clip-space vertex, matching `clip_outcode`.
#[inline]
fn projected_outcode(x: f32, y: f32, z: f32, w: f32) -> u8 {
    let axis = |a: f32, b: f32| {
        let eps = -PROJ_REJECT_MARGIN * (a.abs() + b.abs());
        (a + b < eps, b - a < eps)
    };
    let (x0, x1) = axis(x, w);
    let (y0, y1) = axis(y, w);
    let (z0, z1) = axis(z, w);
    u8::from(x0)
        | (u8::from(x1) << 1)
        | (u8::from(y0) << 2)
        | (u8::from(y1) << 3)
        | (u8::from(z0) << 4)
        | (u8::from(z1) << 5)
}

/// One unique-vertex row of the indexed stream, or `None` past the stream.
#[inline]
fn indexed_row(
    vertices: &[f32],
    stride: usize,
    rows: usize,
    base: usize,
    slot: u32,
) -> Option<&[f32]> {
    let row = base.checked_add(slot as usize)?;
    if row >= rows {
        return None;
    }
    vertex_row(vertices, stride, row)
}

/// The three vertex rows of one indexed triangle, or `None` when a slot is out of range.
fn indexed_tri<'a>(
    vertices: &'a [f32],
    stride: usize,
    rows: usize,
    base: usize,
    slots: &[u32],
) -> Option<(&'a [f32], &'a [f32], &'a [f32])> {
    let &[a, b, c] = slots.first_chunk::<3>()?;
    Some((
        indexed_row(vertices, stride, rows, base, a)?,
        indexed_row(vertices, stride, rows, base, b)?,
        indexed_row(vertices, stride, rows, base, c)?,
    ))
}

/// Geometry-only triangle record for the edge, winding, and bias math.
fn geometry_tri(a: &[f32; 4], b: &[f32; 4], c: &[f32; 4], inv_area: f32) -> PreparedTri {
    PreparedTri {
        pos: [[a[0], a[1]], [b[0], b[1]], [c[0], c[1]]],
        z: [a[2], b[2], c[2]],
        inv_w: [a[3], b[3], c[3]],
        inv_area,
        depth_bias: 0.0,
        min: [0, 0],
        max: [0, 0],
        front_facing: true,
        inv_inv_w: tri_affine_inv_inv_w([a[3], b[3], c[3]]),
        vary_base: 0,
    }
}

/// Appends one triangle's varying block: `(v, d/dx, d/dy)` per slot, or `(flat, 0, 0)`.
/// Flat slots repeat the provoking value directly, so NaN and `-0.0` bit patterns skip
/// the subtraction and keep their exact bits.
fn push_vary_slots(
    vary: &mut Vec<f32>,
    v0: &[f32],
    v1: &[f32],
    v2: &[f32],
    flat_src: &[f32],
    flat_mask: u64,
    iw1: f32,
    iw2: f32,
) {
    for (s, ((&x0, &x1), &x2)) in v0.iter().zip(v1).zip(v2).enumerate() {
        if (flat_mask >> s) & 1 != 0 {
            let fv = flat_src.get(s).copied().unwrap_or(0.0);
            vary.extend_from_slice(&[fv, 0.0, 0.0]);
        } else {
            vary.extend_from_slice(&[x0, (x1 - x0) * iw1, (x2 - x0) * iw2]);
        }
    }
}

/// Fills one clipped-fan vertex's varyings, repeating `flat` for the flat slots.
fn fill_clipped_vary(ctx: &DrawCtx, out: &mut [f32], row: &[f32], flat: &[f32], slots: usize) {
    for (s, slot) in out.iter_mut().enumerate().take(slots) {
        *slot = if ctx.is_flat(s) {
            vert_varying(flat, s)
        } else {
            vert_varying(row, s)
        };
    }
}

impl Binner<'_> {
    /// Admits `add` more triangle/vary/tile elements, flagging `oom` when they do not fit.
    pub(super) fn admit(&mut self, add_tris: usize, add_vary: usize, add_tiles: usize) -> bool {
        let tris = self.tris.len().checked_add(add_tris);
        let vary = self.vary.len().checked_add(add_vary);
        let tiles = self.tri_tiles.len().checked_add(add_tiles);
        let fits = match (tris, vary, tiles) {
            (Some(tris), Some(vary), Some(tiles)) => {
                tris <= self.tris_cap
                    && vary <= self.vary_cap
                    && tiles <= self.tris_cap
                    && (self.max_scratch_bytes == usize::MAX
                        || matches!(
                            self.scratch_bytes(tris, vary, tiles),
                            Some(bytes) if bytes <= self.max_scratch_bytes
                        ))
            }
            _ => false,
        };
        if !fits {
            self.oom = true;
        }
        fits
    }

    /// Estimated live scratch bytes at the given pass-2 lengths, or `None` on overflow.
    pub(super) fn scratch_bytes(&self, tris: usize, vary: usize, tiles: usize) -> Option<usize> {
        let tris = tris.checked_mul(core::mem::size_of::<PreparedTri>() + SORT_BYTES_PER_TRI)?;
        let vary = vary.checked_mul(core::mem::size_of::<f32>())?;
        let tiles = tiles.checked_mul(core::mem::size_of::<TileRange>())?;
        let counts = self
            .bin_counts
            .len()
            .checked_mul(core::mem::size_of::<u32>())?;
        tris.checked_add(vary)?
            .checked_add(tiles)?
            .checked_add(counts)?
            .checked_add(self.proj_bytes)
    }

    /// Largest triangle capacity whose live scratch fits `max_scratch_bytes`.
    fn tris_budget_cap(&self) -> usize {
        if self.max_scratch_bytes == usize::MAX {
            return self.tris_cap;
        }
        let stride = self.ctx.vary_stride;
        let per = core::mem::size_of::<PreparedTri>()
            .saturating_add(core::mem::size_of::<TileRange>())
            .saturating_add(SORT_BYTES_PER_TRI)
            .saturating_add(
                stride
                    .saturating_mul(3)
                    .saturating_mul(core::mem::size_of::<f32>()),
            );
        let counts = self
            .bin_counts
            .len()
            .saturating_mul(core::mem::size_of::<u32>());
        let avail = self
            .max_scratch_bytes
            .saturating_sub(counts)
            .saturating_sub(self.proj_bytes);
        (avail / per.max(1)).min(self.tris_cap)
    }

    fn vary_budget_cap(&self) -> usize {
        let per_tri = self.ctx.vary_stride.saturating_mul(3);
        self.tris_budget_cap()
            .saturating_mul(per_tri)
            .min(self.vary_cap)
    }

    fn reserve_tris(&mut self, need: usize) -> bool {
        if need <= self.tris.capacity() && need <= self.tri_z_keys.capacity() {
            return true;
        }
        let cap = self.tris_budget_cap();
        reserve_within(self.tris, need, cap) && reserve_within(self.tri_z_keys, need, cap)
    }

    fn reserve_tiles(&mut self, need: usize) -> bool {
        if need <= self.tri_tiles.capacity() {
            return true;
        }
        reserve_within(self.tri_tiles, need, self.tris_budget_cap())
    }

    fn reserve_vary(&mut self, need: usize) -> bool {
        if need <= self.vary.capacity() {
            return true;
        }
        reserve_within(self.vary, need, self.vary_budget_cap())
    }

    /// Pre-reserves the pass-2 buffers for `est_tris` more triangles.
    fn reserve_estimate(&mut self, est_tris: usize) {
        if est_tris == 0 {
            return;
        }
        let _ = self.reserve_tris(self.tris.len().saturating_add(est_tris));
        let _ = self.reserve_tiles(self.tri_tiles.len().saturating_add(est_tris));
        if self.ctx.vary_stride > 0 {
            let need = self
                .vary
                .len()
                .saturating_add(est_tris.saturating_mul(self.ctx.vary_stride * 3));
            let _ = self.reserve_vary(need);
        }
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn emit_mode(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        scratch: &mut ClipScratch,
    ) {
        let pairs = can_collapse_rect(self.ctx);
        if !pairs {
            self.reserve_estimate(mode_tri_count(mode, vertices, stride));
        }
        self.emit_mode_tris(mode, vertices, stride, scratch, pairs);
    }

    /// Emits every triangle of `mode`, pairing consecutive ones when a rect may collapse.
    fn emit_mode_tris(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        scratch: &mut ClipScratch,
        pairs: bool,
    ) {
        let count = mode_tri_count(mode, vertices, stride);
        let mut i = 0usize;
        while i < count {
            let Some(t0) = mode_tri(mode, vertices, stride, i) else {
                return;
            };
            let next = if pairs && i + 1 < count {
                mode_tri(mode, vertices, stride, i + 1)
            } else {
                None
            };
            if let Some(t1) = next {
                self.emit_pair(t0, t1, scratch);
                i += 2;
                continue;
            }
            self.emit_triangle(t0.0, t0.1, t0.2, scratch);
            i += 1;
        }
    }

    /// Pre-projects every unique vertex once and emits indexed triangles through the fast path.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    #[inline(never)]
    pub(super) fn emit_indexed_triangles(
        &mut self,
        vertices: &[f32],
        stride: usize,
        indexed: IndexedTriangles<'_>,
        scratch: &mut ClipScratch,
        proj_verts: &mut Vec<ProjectedVert>,
    ) {
        proj_verts.clear();
        let est_tris = (indexed.slots.len() / 3).saturating_mul(indexed.instances);
        self.reserve_estimate(est_tris);
        let IndexedTriangles {
            slots,
            unique_len,
            instances,
        } = indexed;
        if self.oom || slots.len() < 3 || unique_len == 0 || instances == 0 || stride == 0 {
            return;
        }
        if can_collapse_rect(self.ctx) && unique_len.saturating_mul(2) >= slots.len() {
            self.emit_indexed_pairs(vertices, stride, unique_len, instances, slots, scratch);
            return;
        }
        let Some(proj_count) = unique_len.checked_mul(instances) else {
            self.oom = true;
            return;
        };
        let Some(proj_bytes) = proj_count.checked_mul(core::mem::size_of::<ProjectedVert>()) else {
            self.oom = true;
            return;
        };
        if proj_bytes != self.proj_bytes
            || !matches!(self.scratch_bytes(0, 0, 0), Some(bytes) if bytes <= self.max_scratch_bytes)
        {
            self.oom = true;
            return;
        }
        let counts = self
            .bin_counts
            .len()
            .saturating_mul(core::mem::size_of::<u32>());
        let proj_cap = if self.max_scratch_bytes == usize::MAX {
            usize::MAX
        } else {
            self.max_scratch_bytes.saturating_sub(counts) / core::mem::size_of::<ProjectedVert>()
        };
        if !reserve_within(proj_verts, proj_count, proj_cap) {
            self.oom = true;
            return;
        }
        let state = self.ctx.state;
        let vp = state.viewport;
        let vp_x = vp.x as f32;
        let vp_y = vp.y as f32;
        let vp_w = vp.w as f32;
        let vp_h = vp.h as f32;
        let height = self.ctx.height;
        let range = state.depth.range_far - state.depth.range_near;
        let near = state.depth.range_near;
        for row in 0..proj_count {
            let at = row.saturating_mul(stride);
            let clip = vertices
                .get(at..at.saturating_add(4))
                .and_then(|slice| <&[f32; 4]>::try_from(slice).ok());
            let Some(&[x, y, z, w]) = clip else {
                proj_verts.push(ProjectedVert {
                    mask: PROJ_NEEDS_CLIP | PROJ_REJECT_W,
                    ..ProjectedVert::default()
                });
                continue;
            };
            let mut mask = projected_outcode(x, y, z, w);
            let unclipped = w >= MIN_CLIP_W && z + w >= 0.0 && z <= w;
            if !unclipped || !x.is_finite() || !y.is_finite() || !w.is_finite() {
                mask |= PROJ_NEEDS_CLIP;
            }
            if !w.is_finite() || w <= MIN_CLIP_W {
                mask |= PROJ_REJECT_W;
            }
            let (sx, sy, sz, inv_w) = if w >= MIN_CLIP_W {
                let inv_w = 1.0 / w;
                let nx = x * inv_w;
                let ny = y * inv_w;
                let nz = z * inv_w;
                let sx = vp_x + (nx * 0.5 + 0.5) * vp_w;
                let sy = height - (vp_y + (ny * 0.5 + 0.5) * vp_h);
                let sz = (nz * 0.5 + 0.5) * range + near;
                (sx, sy, sz, inv_w)
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
            proj_verts.push(ProjectedVert {
                sx,
                sy,
                z: sz,
                inv_w,
                mask,
            });
        }
        for instance in 0..instances {
            let Some(base) = instance.checked_mul(unique_len) else {
                self.oom = true;
                return;
            };
            let Some(proj_inst) = proj_verts.get(base..base.saturating_add(unique_len)) else {
                continue;
            };
            for tri in slots.chunks_exact(3) {
                if self.oom {
                    return;
                }
                let Some(&[i0, i1, i2]) = tri.first_chunk::<3>() else {
                    continue;
                };
                let (Some(p0), Some(p1), Some(p2)) = (
                    proj_inst.get(i0 as usize),
                    proj_inst.get(i1 as usize),
                    proj_inst.get(i2 as usize),
                ) else {
                    continue;
                };
                if (p0.mask & p1.mask & p2.mask) & PROJ_OUTCODE_MASK != 0 {
                    continue;
                }
                let any_mask = p0.mask | p1.mask | p2.mask;
                let (Some(v0), Some(v1), Some(v2)) = (
                    indexed_row(vertices, stride, proj_count, base, i0),
                    indexed_row(vertices, stride, proj_count, base, i1),
                    indexed_row(vertices, stride, proj_count, base, i2),
                ) else {
                    continue;
                };
                if any_mask & PROJ_NEEDS_CLIP != 0 {
                    self.emit_clipped_triangle(v0, v1, v2, scratch);
                    continue;
                }
                if any_mask & PROJ_REJECT_W != 0 {
                    continue;
                }
                self.emit_projected(p0, p1, p2, v0, v1, v2);
            }
        }
    }

    /// Emits one pre-projected unclipped triangle from its unique vertex rows.
    #[inline]
    fn emit_projected(
        &mut self,
        p0: &ProjectedVert,
        p1: &ProjectedVert,
        p2: &ProjectedVert,
        a: &[f32],
        b: &[f32],
        c: &[f32],
    ) {
        let proj = [
            [p0.sx, p0.sy, p0.z, p0.inv_w],
            [p1.sx, p1.sy, p1.z, p1.inv_w],
            [p2.sx, p2.sy, p2.z, p2.inv_w],
        ];
        if let Some(prepared) = self.prepare(&proj[0], &proj[1], &proj[2], true) {
            self.commit_prepared(&prepared, &proj, a, b, c);
        }
    }

    /// Emits indexed triangles in consecutive pairs so an axis-aligned screen rect can collapse.
    #[inline(never)]
    fn emit_indexed_pairs(
        &mut self,
        vertices: &[f32],
        stride: usize,
        unique_len: usize,
        instances: usize,
        slots: &[u32],
        scratch: &mut ClipScratch,
    ) {
        let Some(rows) = unique_len.checked_mul(instances) else {
            self.oom = true;
            return;
        };
        for instance in 0..instances {
            let Some(base) = instance.checked_mul(unique_len) else {
                self.oom = true;
                return;
            };
            let mut chunks = slots.chunks_exact(3);
            while let Some(t0) = chunks.next() {
                if self.oom {
                    return;
                }
                let Some(tri0) = indexed_tri(vertices, stride, rows, base, t0) else {
                    continue;
                };
                let tri1 = chunks
                    .next()
                    .and_then(|t1| indexed_tri(vertices, stride, rows, base, t1));
                match tri1 {
                    Some(tri1) => self.emit_pair(tri0, tri1, scratch),
                    None => self.emit_triangle(tri0.0, tri0.1, tri0.2, scratch),
                }
            }
        }
    }

    pub(super) fn emit_triangle(
        &mut self,
        a: &[f32],
        b: &[f32],
        c: &[f32],
        scratch: &mut ClipScratch,
    ) {
        if self.oom {
            return;
        }
        // Both planes are one compare per vertex: `z + w` is the near plane and `z - w`
        // the far plane, so an in-frustum triangle pays three extra compares and nothing
        // else. Anything failing goes to the cold clipper below.
        if tri_unclipped(a, b, c) {
            self.emit_unclipped(a, b, c);
        } else {
            self.emit_clipped_triangle(a, b, c, scratch);
        }
    }

    /// Projects and prepares one unclipped triangle before its varyings are appended.
    fn project_prepare(
        &self,
        a: &[f32],
        b: &[f32],
        c: &[f32],
    ) -> Option<(PreparedPush, [[f32; 4]; 3])> {
        let ctx = self.ctx;
        let (Some(ac), Some(bc), Some(cc)) = (
            a.get(..4).and_then(|s| s.try_into().ok()),
            b.get(..4).and_then(|s| s.try_into().ok()),
            c.get(..4).and_then(|s| s.try_into().ok()),
        ) else {
            return None;
        };
        let (Some((pa, za, iwa)), Some((pb, zb, iwb)), Some((pc, zc, iwc))) = (
            project_clip(ac, ctx.state, ctx.height),
            project_clip(bc, ctx.state, ctx.height),
            project_clip(cc, ctx.state, ctx.height),
        ) else {
            return None;
        };
        let proj = [
            [pa[0], pa[1], za, iwa],
            [pb[0], pb[1], zb, iwb],
            [pc[0], pc[1], zc, iwc],
        ];
        let prepared = self.prepare(&proj[0], &proj[1], &proj[2], true)?;
        Some((prepared, proj))
    }

    /// Reserves one triangle's varying block and returns its arena base.
    fn append_varyings(
        &mut self,
        prepared: &PreparedPush,
        proj: &[[f32; 4]; 3],
        a: &[f32],
        b: &[f32],
        c: &[f32],
    ) -> Option<usize> {
        let ctx = self.ctx;
        let slots = ctx.vary_stride;
        let Some(add_vary) = slots.checked_mul(3) else {
            self.oom = true;
            return None;
        };
        if !self.admit(1, add_vary, 1) {
            return None;
        }
        let vary_need = self.vary.len() + add_vary;
        if !self.reserve_vary(vary_need) {
            self.oom = true;
            return None;
        }
        let vary_base = self.vary.len();
        let hdr = CLIP_HEADER_FLOATS;
        let avail = a
            .len()
            .min(b.len())
            .min(c.len())
            .saturating_sub(hdr)
            .min(slots);
        let av = a.get(hdr..hdr + avail)?;
        let bv = b.get(hdr..hdr + avail)?;
        let cv = c.get(hdr..hdr + avail)?;
        let (v0, v1, v2, iw1, iw2) = if prepared.swapped {
            (av, cv, bv, proj[2][3], proj[1][3])
        } else {
            (av, bv, cv, proj[1][3], proj[2][3])
        };
        // `admit` already reserved this block, so the extends cannot grow the arena.
        push_vary_slots(&mut self.vary, v0, v1, v2, cv, ctx.flat_mask, iw1, iw2);
        // Slots past the vertex stride read as 0.0, matching `vert_varying`'s fallback.
        if avail < slots {
            self.vary.resize(vary_need, 0.0);
        }
        Some(vary_base)
    }

    /// Appends the varyings for one prepared triangle and commits it.
    fn commit_prepared(
        &mut self,
        prep: &PreparedPush,
        proj: &[[f32; 4]; 3],
        a: &[f32],
        b: &[f32],
        c: &[f32],
    ) {
        if let Some(vary_base) = self.append_varyings(prep, proj, a, b, c) {
            self.commit(prep, vary_base);
        }
    }

    /// Commits one prepared triangle when the projection produced one.
    fn commit_prepared_opt(
        &mut self,
        prepared: Option<&(PreparedPush, [[f32; 4]; 3])>,
        a: &[f32],
        b: &[f32],
        c: &[f32],
    ) {
        if let Some((prep, proj)) = prepared {
            self.commit_prepared(prep, proj, a, b, c);
        }
    }

    /// Hot path: the triangle is fully in front of the near plane, so it needs no clipping.
    #[inline(never)]
    pub(super) fn emit_unclipped(&mut self, a: &[f32], b: &[f32], c: &[f32]) {
        if let Some((prepared, proj)) = self.project_prepare(a, b, c) {
            self.commit_prepared(&prepared, &proj, a, b, c);
        }
    }

    /// Emits two consecutive triangles, collapsing an axis-aligned coplanar rect pair.
    #[inline(never)]
    fn emit_pair(
        &mut self,
        t0: (&[f32], &[f32], &[f32]),
        t1: (&[f32], &[f32], &[f32]),
        scratch: &mut ClipScratch,
    ) {
        if self.oom {
            return;
        }
        let (a0, b0, c0) = t0;
        let (a1, b1, c1) = t1;
        if !tri_unclipped(a0, b0, c0) || !tri_unclipped(a1, b1, c1) {
            self.emit_triangle(a0, b0, c0, scratch);
            self.emit_triangle(a1, b1, c1, scratch);
            return;
        }
        let p0 = self.project_prepare(a0, b0, c0);
        let p1 = self.project_prepare(a1, b1, c1);
        if let (Some((prep0, proj0)), Some((prep1, _))) = (&p0, &p1) {
            let n0 = if prep0.swapped {
                [a0, c0, b0]
            } else {
                [a0, b0, c0]
            };
            let n1 = if prep1.swapped {
                [a1, c1, b1]
            } else {
                [a1, b1, c1]
            };
            let cand0 = RectTri {
                tri: prep0.tri,
                vary: n0,
                flat: c0,
            };
            let cand1 = RectTri {
                tri: prep1.tri,
                vary: n1,
                flat: c1,
            };
            if let Some(rect) = try_collapse_rect_pair(self.ctx, &cand0, &cand1) {
                if let Some(vary_base) = self.append_varyings(prep0, proj0, a0, b0, c0) {
                    let push = PreparedPush {
                        tri: rect,
                        swapped: prep0.swapped,
                    };
                    self.commit(&push, vary_base);
                }
                return;
            }
        }
        self.commit_prepared_opt(p0.as_ref(), a0, b0, c0);
        if self.oom {
            return;
        }
        self.commit_prepared_opt(p1.as_ref(), a1, b1, c1);
    }

    /// Cold path: clips against the near and far planes, then fans the resulting polygon.
    #[cold]
    #[inline(never)]
    pub(super) fn emit_clipped_triangle(
        &mut self,
        a: &[f32],
        b: &[f32],
        c: &[f32],
        scratch: &mut ClipScratch,
    ) {
        let stride = a.len();
        let ClipScratch {
            poly,
            scratch: buf,
            proj,
            va,
            vb,
            vc,
        } = scratch;
        for (i, v) in [a, b, c].into_iter().enumerate() {
            for (dst, &src) in poly[i].iter_mut().zip(v) {
                *dst = src;
            }
        }
        let n = clip_halfspace(poly, 3, stride, buf, ClipPlane::BehindEye);
        if n < 3 {
            return;
        }
        let n = clip_halfspace(buf, n, stride, poly, ClipPlane::Near);
        if n < 3 {
            return;
        }
        // Far plane `z <= w`: geometry beyond it is cut away instead of flattening to 1.0.
        let n = clip_halfspace(poly, n, stride, buf, ClipPlane::Far);
        if n < 3 {
            return;
        }
        for i in 0..n {
            let Some(row) = buf.get(i) else { return };
            let Some((pos, z, inv_w)) =
                project_clipped_vertex(row, self.ctx.state, self.ctx.height)
            else {
                return;
            };
            if let Some(p) = proj.get_mut(i) {
                *p = [pos[0], pos[1], z, inv_w];
            }
        }
        let slots = self.ctx.vary_stride;
        // A source vertex at or behind the eye has no unclipped winding to cull against.
        let winding_known = a.get(3).copied().unwrap_or(0.0) > 0.0
            && b.get(3).copied().unwrap_or(0.0) > 0.0
            && c.get(3).copied().unwrap_or(0.0) > 0.0;
        for i in 1..n - 1 {
            let (Some(row0), Some(row_i), Some(row_i1)) = (buf.first(), buf.get(i), buf.get(i + 1))
            else {
                continue;
            };
            // Flat slots repeat the provoking value, so `(v, 0, 0)` reproduces it.
            fill_clipped_vary(self.ctx, va, row0, c, slots);
            fill_clipped_vary(self.ctx, vb, row_i, c, slots);
            fill_clipped_vary(self.ctx, vc, row_i1, c, slots);
            let (Some(p0), Some(pi), Some(pi1)) = (proj.first(), proj.get(i), proj.get(i + 1))
            else {
                continue;
            };
            let va_s = va.get(..slots).unwrap_or(&[]);
            let vb_s = vb.get(..slots).unwrap_or(&[]);
            let vc_s = vc.get(..slots).unwrap_or(&[]);
            self.push(p0, pi, pi1, pi[3], pi1[3], va_s, vb_s, vc_s, winding_known);
        }
    }

    /// Winding, culling, and screen-bounds checks that run before varyings are built.
    pub(super) fn prepare(
        &self,
        a: &[f32; 4],
        b: &[f32; 4],
        c: &[f32; 4],
        winding_known: bool,
    ) -> Option<PreparedPush> {
        // f64 area, differences included: a near-eye `w` makes the screen deltas huge, so
        // f32 products overflow (inf - inf = NaN) and f32 differences lose the small
        // terms, either of which silently drops a visible triangle.
        let area = (b[0] as f64 - a[0] as f64) * (c[1] as f64 - a[1] as f64)
            - (b[1] as f64 - a[1] as f64) * (c[0] as f64 - a[0] as f64);
        if !area.is_finite() || area == 0.0 {
            return None;
        }
        let area_pos = area > 0.0;
        let swapped = !area_pos;
        let front = swapped == matches!(self.ctx.state.front_face, FrontFace::Ccw);
        let culled = match self.ctx.state.cull_mode {
            CullMode::None => false,
            CullMode::FrontAndBack => true,
            // An eye-plane cut leaves the unclipped winding undefined, and `triangle_rejected`
            // defers culling for it, so culling here would drop pixels that stage keeps.
            _ if !winding_known => false,
            CullMode::Front => front,
            CullMode::Back => !front,
        };
        if culled {
            return None;
        }
        // Culling and clipping happen first, then the winding swap keeps the varyings
        // in the same vertex order as the normalized positions.
        let (b, c) = if swapped { (c, b) } else { (b, c) };
        let [ox, oy] = self.ctx.state.sample_offset;
        let min_x = a[0].min(b[0]).min(c[0]) - ox;
        let max_x = a[0].max(b[0]).max(c[0]) - ox;
        let min_y = a[1].min(b[1]).min(c[1]) - oy;
        let max_y = a[1].max(b[1]).max(c[1]) - oy;
        if !(min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite()) {
            return None;
        }
        let clip = self.ctx.clip;
        // `clip.w`/`clip.h` are non-negative, so max-then-min replaces a panicking clamp.
        let (cx0, cx1) = (clip.x, clip.x + clip.w);
        let (cy0, cy1) = (clip.y, clip.y + clip.h);
        let x0 = (min_x.floor() as i32).max(cx0).min(cx1);
        let x1 = (max_x.ceil() as i32).max(cx0).min(cx1);
        let y0 = (min_y.floor() as i32).max(cy0).min(cy1);
        let y1 = (max_y.ceil() as i32).max(cy0).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        // Sample points sit at `x + 0.5`, so a triangle whose clipped box misses every
        // centre paints nothing. Rejecting here skips the area reciprocal, edge planes,
        // and varying gradients a zero-coverage triangle would still pay for.
        if !covers_a_pixel_center(min_x, max_x, min_y, max_y) {
            return None;
        }
        let inv_area = (1.0 / area.abs()) as f32;
        let depth_bias = self.depth_bias(a, b, c, inv_area);
        Some(PreparedPush {
            tri: PreparedTri {
                depth_bias,
                min: [x0, y0],
                max: [x1, y1],
                front_facing: front,
                ..geometry_tri(a, b, c, inv_area)
            },
            swapped,
        })
    }

    /// Appends a prepared triangle and its binning footprint to the pass-2 buffers.
    pub(super) fn commit(&mut self, p: &PreparedPush, vary_base: usize) {
        let tris_need = self.tris.len() + 1;
        if !self.reserve_tris(tris_need) {
            self.oom = true;
            return;
        }
        let tiles_need = self.tri_tiles.len() + 1;
        if !self.reserve_tiles(tiles_need) {
            self.oom = true;
            return;
        }
        let clip = self.ctx.clip;
        let (x0, y0) = (p.tri.min[0], p.tri.min[1]);
        let (x1, y1) = (p.tri.max[0], p.tri.max[1]);
        let mut tri = p.tri;
        tri.vary_base = vary_base;
        let sample_shifted = self.ctx.state.sample_offset != [0.0, 0.0];
        let pos = if tri.is_rect() || sample_shifted {
            None
        } else {
            Some(tri.pos)
        };
        self.tris.push(tri);
        self.tri_z_keys
            .push(f32_sort_key(tri.z[0].min(tri.z[1]).min(tri.z[2])));
        let (tx0, tx1) = ((x0 - clip.x) / TILE_SIZE, (x1 - 1 - clip.x) / TILE_SIZE);
        let (ty0, ty1) = ((y0 - clip.y) / TILE_SIZE, (y1 - 1 - clip.y) / TILE_SIZE);
        let range = TileRange::new(tx0, ty0, tx1, ty1, [clip.x, clip.y], pos);
        self.tri_tiles.push(range);
        if tx0 == tx1 && ty0 == ty1 {
            if let Ok(tile) = usize::try_from(ty0 * self.tiles_x + tx0) {
                if let Some(count) = self.bin_counts.get_mut(tile) {
                    *count += 1;
                }
            }
        } else if range.rejects() {
            count_tri_bins_reject(self.bin_counts, self.tiles_x, &range);
        } else {
            count_tri_bins(self.bin_counts, self.tiles_x, tx0, ty0, tx1, ty1);
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push(
        &mut self,
        a: &[f32; 4],
        b: &[f32; 4],
        c: &[f32; 4],
        iw1: f32,
        iw2: f32,
        va: &[f32],
        vb: &[f32],
        vc: &[f32],
        winding_known: bool,
    ) {
        let Some(p) = self.prepare(a, b, c, winding_known) else {
            return;
        };
        let Some(add_vary) = va.len().checked_mul(3) else {
            self.oom = true;
            return;
        };
        if !self.admit(1, add_vary, 1) {
            return;
        }
        let vary_need = self.vary.len() + add_vary;
        if !self.reserve_vary(vary_need) {
            self.oom = true;
            return;
        }
        let vary_base = self.vary.len();
        let (o0, o1, o2) = if p.swapped {
            (va, vc, vb)
        } else {
            (va, vb, vc)
        };
        let (iw1, iw2) = if p.swapped { (iw2, iw1) } else { (iw1, iw2) };
        push_vary_slots(&mut self.vary, o0, o1, o2, o0, self.ctx.flat_mask, iw1, iw2);
        self.commit(&p, vary_base);
    }

    /// `glPolygonOffset` bias from the maximum window-depth slope of the triangle.
    pub(super) fn depth_bias(
        &self,
        a: &[f32; 4],
        b: &[f32; 4],
        c: &[f32; 4],
        inv_area: f32,
    ) -> f32 {
        let state = self.ctx.state;
        if !state.polygon_offset_enabled {
            return 0.0;
        }
        let e = geometry_tri(a, b, c, inv_area);
        let edges = e.edges();
        let dzdx = ((e.z[1] - e.z[0]) * edges[1].a + (e.z[2] - e.z[0]) * edges[2].a) * inv_area;
        let dzdy = ((e.z[1] - e.z[0]) * edges[1].b + (e.z[2] - e.z[0]) * edges[2].b) * inv_area;
        let slope = dzdx.abs().max(dzdy.abs());
        let r = 1.0 / 16_777_216.0;
        state.polygon_offset_factor * slope + state.polygon_offset_units * r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rasterizer() -> Rasterizer {
        Rasterizer::new()
    }

    fn tile_range(tx0: i32, ty0: i32, tx1: i32, ty1: i32) -> TileRange {
        TileRange::new(tx0, ty0, tx1, ty1, [0, 0], None)
    }

    #[test]
    fn build_bins_empty_clears_counts_and_writes_zero_offsets() {
        let mut r = rasterizer();
        r.bin_counts = vec![0; 4];
        r.build_bins(4, 2);
        assert_eq!(&r.bin_offsets[..=4], &[0, 0, 0, 0, 0]);
        assert_eq!(&r.bin_cursor[..4], &[0, 0, 0, 0]);
        assert!(r.bin_tris.is_empty());
        assert!(r.bin_counts[..4].iter().all(|&count| count == 0));
    }

    #[test]
    fn build_bins_single_tile_scatters_triangle_index() {
        let mut r = rasterizer();
        r.bin_counts = vec![0, 1, 0, 0];
        r.tri_tiles = vec![tile_range(1, 0, 1, 0)];
        r.build_bins(4, 2);
        assert_eq!(&r.bin_offsets[..=4], &[0, 0, 1, 1, 1]);
        assert_eq!(&r.bin_cursor[..4], &[0, 1, 1, 1]);
        assert_eq!(&r.bin_tris[..1], &[0]);
        assert!(r.bin_counts[..4].iter().all(|&count| count == 0));
    }

    #[test]
    fn build_bins_multi_tile_fills_each_touched_tile() {
        let mut r = rasterizer();
        r.bin_counts = vec![2, 1, 1, 0];
        r.tri_tiles = vec![tile_range(0, 0, 1, 0), tile_range(0, 0, 0, 1)];
        r.build_bins(4, 2);
        assert_eq!(&r.bin_offsets[..=4], &[0, 2, 3, 4, 4]);
        assert_eq!(&r.bin_cursor[..4], &[2, 3, 4, 4]);
        assert_eq!(&r.bin_tris[..4], &[0, 1, 0, 1]);
        assert!(r.bin_counts[..4].iter().all(|&count| count == 0));
    }

    #[test]
    fn build_bins_front_to_back_order_uses_sort_order() {
        let mut r = rasterizer();
        r.bin_counts = vec![2, 1, 1, 0];
        r.tri_tiles = vec![tile_range(0, 0, 1, 0), tile_range(0, 0, 0, 1)];
        r.sort_active = true;
        r.sort_a = vec![(1u64 << 32) | 1, 2u64 << 32];
        r.build_bins(4, 2);
        assert_eq!(&r.bin_offsets[..=4], &[0, 2, 3, 4, 4]);
        assert_eq!(&r.bin_tris[..4], &[1, 0, 0, 1]);
        assert!(r.bin_counts[..4].iter().all(|&count| count == 0));
    }

    #[test]
    fn build_bins_clipped_and_out_of_bounds_tiles_are_skipped() {
        let range = tile_range(1, 1, 3, 2);
        let mut raster = rasterizer();
        raster.bin_counts = vec![0; 4];
        count_tri_bins(&mut raster.bin_counts, 2, 1, 1, 3, 2);
        assert_eq!(&raster.bin_counts[..4], &[0, 0, 0, 1]);
        let mut cursor = [0u32, 0, 0, 0];
        let mut bins = [9u32; 1];
        scatter_tri_bins(&mut cursor, &mut bins, 2, 7, range);
        assert_eq!(cursor, [0, 0, 0, 1]);
        assert_eq!(bins, [7]);

        let mut clipped = rasterizer();
        clipped.bin_counts = vec![0, 0, 0, 1];
        clipped.tri_tiles = vec![range];
        clipped.build_bins(4, 2);
        assert_eq!(&clipped.bin_offsets[..=4], &[0, 0, 0, 0, 1]);
        assert_eq!(&clipped.bin_cursor[..4], &[0, 0, 0, 1]);
        assert_eq!(&clipped.bin_tris[..1], &[0]);
        assert!(clipped.bin_counts[..4].iter().all(|&count| count == 0));

        let mut flat = [0u32; 4];
        count_tri_bins(&mut flat, 2, 0, 0, 1, 1);
        assert_eq!(flat, [1, 1, 1, 1]);
        let mut reject_counts = [0u32; 4];
        let reject_range = TileRange::new(
            0,
            0,
            1,
            1,
            [0, 0],
            Some([[0.0, 0.0], [40.0, 0.0], [0.0, 40.0]]),
        );
        count_tri_bins_reject(&mut reject_counts, 2, &reject_range);
        assert_eq!(reject_counts, [1, 1, 1, 0]);
        let mut cursor = [0u32, 1, 2, 3];
        let mut bins = [9u32; 3];
        scatter_tri_bins(&mut cursor, &mut bins, 2, 5, reject_range);
        assert_eq!(cursor, [1, 2, 3, 3]);
        assert_eq!(bins, [5, 5, 5]);

        let mut rejected = rasterizer();
        rejected.bin_counts = vec![1, 1, 1, 0];
        rejected.tri_tiles = vec![reject_range];
        rejected.build_bins(4, 2);
        assert_eq!(&rejected.bin_offsets[..=4], &[0, 1, 2, 3, 3]);
        assert_eq!(&rejected.bin_cursor[..4], &[1, 2, 3, 3]);
        assert_eq!(&rejected.bin_tris[..3], &[0, 0, 0]);
        assert!(rejected.bin_counts[..4].iter().all(|&count| count == 0));

        let single = tile_range(0, 1, 0, 1);
        let mut cursor = [0u32, 0, 0, 0];
        let mut bins = [9u32; 1];
        scatter_tri_bins(&mut cursor, &mut bins, 2, 3, single);
        assert_eq!(cursor, [0, 0, 1, 0]);
        assert_eq!(bins, [3]);
    }
}
