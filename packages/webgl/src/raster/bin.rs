// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Per-nibble lane masks: `NIBBLE_MASKS[n][i]` is all-ones when bit `i` of `n` is set.
pub(super) const NIBBLE_MASKS: [[u32; 4]; 16] = [
    [0, 0, 0, 0],
    [!0, 0, 0, 0],
    [0, !0, 0, 0],
    [!0, !0, 0, 0],
    [0, 0, !0, 0],
    [!0, 0, !0, 0],
    [0, !0, !0, 0],
    [!0, !0, !0, 0],
    [0, 0, 0, !0],
    [!0, 0, 0, !0],
    [0, !0, 0, !0],
    [!0, !0, 0, !0],
    [0, 0, !0, !0],
    [!0, 0, !0, !0],
    [0, !0, !0, !0],
    [!0, !0, !0, !0],
];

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
/// `PreparedTri::edge` bit for bit.
fn tile_edges(pos: [[f32; 2]; 3]) -> [(f32, f32, f32); 3] {
    core::array::from_fn(|i| {
        let p = pos[i];
        let q = pos[(i + 1) % 3];
        (p[1] - q[1], q[0] - p[0], p[0] * q[1] - q[0] * p[1])
    })
}

/// True when no edge rejects the tile, evaluating each edge at its most positive
/// corner pixel centre with the rasterizer's own arithmetic and rounding order.
fn tile_passes(edges: &[(f32, f32, f32); 3], range: &TileRange, tx: i32, ty: i32) -> bool {
    let [ox, oy] = range.tile_origin();
    for &(a, b, c) in edges {
        let px = if a >= 0.0 { TILE_SIZE - 1 } else { 0 };
        let py = if b >= 0.0 { TILE_SIZE - 1 } else { 0 };
        let x = (ox + tx * TILE_SIZE + px) as f32 + 0.5;
        let y = (oy + ty * TILE_SIZE + py) as f32 + 0.5;
        let by = b * y;
        let ey = by + c;
        let ax = a * x;
        let e = ax + ey;
        if e < -TILE_REJECT_EPS {
            return false;
        }
    }
    true
}

/// Adds one to the bin count of every non-rejected tile in `range`.
fn count_tri_bins_reject(bin_counts: &mut [u32], tiles_x: i32, range: &TileRange) {
    let [tx0, ty0, tx1, ty1] = range.tile_bounds();
    let edges = tile_edges(range.pos);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if !tile_passes(&edges, range, tx, ty) {
                continue;
            }
            let Ok(tile) = usize::try_from(ty * tiles_x + tx) else {
                continue;
            };
            if let Some(count) = bin_counts.get_mut(tile) {
                *count += 1;
            }
        }
    }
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

/// Counts one 8-bit digit slice of the packed sort keys into `counts`.
pub(super) fn radix_histogram(src: &[u64], counts: &mut [u32], shift: u32) {
    for &e in src {
        let digit = (((e >> 32) as u32) >> shift) & 0xFF;
        if let Some(slot) = counts.get_mut(digit as usize) {
            *slot += 1;
        }
    }
}

/// Scatters packed sort keys into `to` by one 8-bit digit slice using `counts` cursors.
pub(super) fn radix_scatter(from: &[u64], to: &mut [u64], counts: &mut [u32], shift: u32) {
    for &e in from {
        let digit = (((e >> 32) as u32) >> shift) & 0xFF;
        if let Some(slot) = counts.get_mut(digit as usize) {
            let at = *slot as usize;
            *slot += 1;
            if let Some(dst) = to.get_mut(at) {
                *dst = e;
            }
        }
    }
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
    let span = (tx1 - tx0 + 1) as usize;
    for ty in ty0..=ty1 {
        let Ok(start) = usize::try_from(ty * tiles_x + tx0) else {
            continue;
        };
        let end = start.saturating_add(span).min(bin_counts.len());
        let Some(row) = bin_counts.get_mut(start..end) else {
            continue;
        };
        for count in row {
            *count += 1;
        }
    }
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
    let edges = if range.rejects() {
        Some(tile_edges(range.pos))
    } else {
        None
    };
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if let Some(edges) = &edges {
                if !tile_passes(edges, &range, tx, ty) {
                    continue;
                }
            }
            let tile = ty * tiles_x + tx;
            if tile < 0 {
                continue;
            }
            let Some(slot) = bin_cursor.get_mut(tile as usize) else {
                continue;
            };
            let at = *slot as usize;
            if let Some(dst) = bin_tris.get_mut(at) {
                *dst = tri;
                *slot += 1;
            }
        }
    }
}

/// One triangle of a triangle strip, with the alternating swap that keeps winding.
fn strip_triangle(vertices: &[f32], stride: usize, j: usize) -> (&[f32], &[f32], &[f32]) {
    let a = &vertices[j * stride..(j + 1) * stride];
    let b = &vertices[(j + 1) * stride..(j + 2) * stride];
    let c = &vertices[(j + 2) * stride..(j + 3) * stride];
    if j.is_multiple_of(2) {
        (a, b, c)
    } else {
        (b, a, c)
    }
}

/// One triangle of a triangle fan sharing the first vertex.
fn fan_triangle(vertices: &[f32], stride: usize, i: usize) -> (&[f32], &[f32], &[f32]) {
    let a = &vertices[..stride];
    let b = &vertices[i * stride..(i + 1) * stride];
    let c = &vertices[(i + 1) * stride..(i + 2) * stride];
    (a, b, c)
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
                    && matches!(
                        self.scratch_bytes(tris, vary, tiles),
                        Some(bytes) if bytes <= self.max_scratch_bytes
                    )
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
            .checked_add(counts)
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
        let avail = self.max_scratch_bytes.saturating_sub(counts);
        (avail / per.max(1)).min(self.tris_cap)
    }

    fn vary_budget_cap(&self) -> usize {
        let per_tri = self.ctx.vary_stride.saturating_mul(3);
        self.tris_budget_cap()
            .saturating_mul(per_tri)
            .min(self.vary_cap)
    }

    fn reserve_tris(&mut self, need: usize) -> bool {
        if need <= self.tris.capacity() {
            return true;
        }
        reserve_within(self.tris, need, self.tris_budget_cap())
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

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn emit_mode(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        scratch: &mut ClipScratch,
    ) {
        if can_collapse_rect(self.ctx) {
            self.emit_mode_pairs(mode, vertices, stride, scratch);
            return;
        }
        match mode {
            PrimitiveMode::Triangles => {
                for tri in vertices.chunks_exact(stride * 3) {
                    let (a, rest) = tri.split_at(stride);
                    let (b, c) = rest.split_at(stride);
                    self.emit_triangle(a, b, c, scratch);
                }
            }
            PrimitiveMode::TriangleStrip => {
                let count = vertices.len() / stride;
                for i in 0..count.saturating_sub(2) {
                    let (a, b, c) = strip_triangle(vertices, stride, i);
                    self.emit_triangle(a, b, c, scratch);
                }
            }
            PrimitiveMode::TriangleFan => {
                let count = vertices.len() / stride;
                for i in 1..count.saturating_sub(1) {
                    let (a, b, c) = fan_triangle(vertices, stride, i);
                    self.emit_triangle(a, b, c, scratch);
                }
            }
            _ => {}
        }
    }

    /// Emits triangles in consecutive pairs so an axis-aligned screen rect can collapse.
    fn emit_mode_pairs(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        scratch: &mut ClipScratch,
    ) {
        match mode {
            PrimitiveMode::Triangles => {
                let mut chunks = vertices.chunks_exact(stride * 3);
                while let Some(t0) = chunks.next() {
                    let (a0, rest0) = t0.split_at(stride);
                    let (b0, c0) = rest0.split_at(stride);
                    if let Some(t1) = chunks.next() {
                        let (a1, rest1) = t1.split_at(stride);
                        let (b1, c1) = rest1.split_at(stride);
                        self.emit_pair((a0, b0, c0), (a1, b1, c1), scratch);
                    } else {
                        self.emit_triangle(a0, b0, c0, scratch);
                    }
                }
            }
            PrimitiveMode::TriangleStrip => {
                let count = vertices.len() / stride;
                let tris = count.saturating_sub(2);
                let mut j = 0usize;
                while j < tris {
                    if j + 1 < tris {
                        let t0 = strip_triangle(vertices, stride, j);
                        let t1 = strip_triangle(vertices, stride, j + 1);
                        self.emit_pair(t0, t1, scratch);
                        j += 2;
                    } else {
                        let t0 = strip_triangle(vertices, stride, j);
                        self.emit_triangle(t0.0, t0.1, t0.2, scratch);
                        j += 1;
                    }
                }
            }
            PrimitiveMode::TriangleFan => {
                let count = vertices.len() / stride;
                let tris = count.saturating_sub(2);
                let mut i = 1usize;
                while i <= tris {
                    if i < tris {
                        let t0 = fan_triangle(vertices, stride, i);
                        let t1 = fan_triangle(vertices, stride, i + 1);
                        self.emit_pair(t0, t1, scratch);
                        i += 2;
                    } else {
                        let t0 = fan_triangle(vertices, stride, i);
                        self.emit_triangle(t0.0, t0.1, t0.2, scratch);
                        i += 1;
                    }
                }
            }
            _ => {}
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
        let flat_mask = ctx.flat_mask;
        for (s, (((&x0, &x1), &x2), &fv)) in v0.iter().zip(v1).zip(v2).zip(cv).enumerate() {
            // Flat slots repeat the provoking value, so `(v, 0, 0)` reproduces it exactly.
            let (a0, b0, c0) = if (flat_mask >> s) & 1 != 0 {
                (fv, fv, fv)
            } else {
                (x0, x1, x2)
            };
            // `admit` already reserved this triple, so the extend cannot grow the arena.
            self.vary
                .extend_from_slice(&[a0, (b0 - a0) * iw1, (c0 - a0) * iw2]);
        }
        // Slots past the vertex stride read as 0.0, matching `vert_varying`'s fallback.
        if avail < slots {
            self.vary.resize(vary_need, 0.0);
        }
        Some(vary_base)
    }

    /// Hot path: the triangle is fully in front of the near plane, so it needs no clipping.
    #[inline(never)]
    pub(super) fn emit_unclipped(&mut self, a: &[f32], b: &[f32], c: &[f32]) {
        let Some((prepared, proj)) = self.project_prepare(a, b, c) else {
            return;
        };
        let Some(vary_base) = self.append_varyings(&prepared, &proj, a, b, c) else {
            return;
        };
        self.commit(&prepared, vary_base);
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
        match (p0, p1) {
            (Some((prep0, proj0)), Some((prep1, proj1))) => {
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
                    if let Some(vary_base) = self.append_varyings(&prep0, &proj0, a0, b0, c0) {
                        let push = PreparedPush {
                            tri: rect,
                            swapped: prep0.swapped,
                        };
                        self.commit(&push, vary_base);
                    }
                    return;
                }
                if let Some(vary_base) = self.append_varyings(&prep0, &proj0, a0, b0, c0) {
                    self.commit(&prep0, vary_base);
                }
                if self.oom {
                    return;
                }
                if let Some(vary_base) = self.append_varyings(&prep1, &proj1, a1, b1, c1) {
                    self.commit(&prep1, vary_base);
                }
            }
            (p0, p1) => {
                if let Some((prep, proj)) = p0 {
                    if let Some(vary_base) = self.append_varyings(&prep, &proj, a0, b0, c0) {
                        self.commit(&prep, vary_base);
                    }
                }
                if self.oom {
                    return;
                }
                if let Some((prep, proj)) = p1 {
                    if let Some(vary_base) = self.append_varyings(&prep, &proj, a1, b1, c1) {
                        self.commit(&prep, vary_base);
                    }
                }
            }
        }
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
        for (dst, &src) in poly[0].iter_mut().zip(a) {
            *dst = src;
        }
        for (dst, &src) in poly[1].iter_mut().zip(b) {
            *dst = src;
        }
        for (dst, &src) in poly[2].iter_mut().zip(c) {
            *dst = src;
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
            for (s, out) in va.iter_mut().enumerate().take(slots) {
                // Flat slots repeat the provoking value, so `(v, 0, 0)` reproduces it.
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row0, s)
                };
            }
            for (s, out) in vb.iter_mut().enumerate().take(slots) {
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row_i, s)
                };
            }
            for (s, out) in vc.iter_mut().enumerate().take(slots) {
                *out = if self.ctx.is_flat(s) {
                    vert_varying(c, s)
                } else {
                    vert_varying(row_i1, s)
                };
            }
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
        let min_x = a[0].min(b[0]).min(c[0]);
        let max_x = a[0].max(b[0]).max(c[0]);
        let min_y = a[1].min(b[1]).min(c[1]);
        let max_y = a[1].max(b[1]).max(c[1]);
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
                pos: [[a[0], a[1]], [b[0], b[1]], [c[0], c[1]]],
                z: [a[2], b[2], c[2]],
                inv_w: [a[3], b[3], c[3]],
                inv_area,
                depth_bias,
                min: [x0, y0],
                max: [x1, y1],
                front_facing: front,
                inv_inv_w: tri_affine_inv_inv_w([a[3], b[3], c[3]]),
                vary_base: 0,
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
        let pos = if tri.is_rect() { None } else { Some(tri.pos) };
        self.tris.push(tri);
        let (tx0, tx1) = ((x0 - clip.x) / TILE_SIZE, (x1 - 1 - clip.x) / TILE_SIZE);
        let (ty0, ty1) = ((y0 - clip.y) / TILE_SIZE, (y1 - 1 - clip.y) / TILE_SIZE);
        let range = TileRange::new(tx0, ty0, tx1, ty1, [clip.x, clip.y], pos);
        self.tri_tiles.push(range);
        if range.rejects() {
            count_tri_bins_reject(self.bin_counts, self.tiles_x, &range);
        } else if tx0 == tx1 && ty0 == ty1 {
            if let Ok(tile) = usize::try_from(ty0 * self.tiles_x + tx0) {
                if let Some(count) = self.bin_counts.get_mut(tile) {
                    *count += 1;
                }
            }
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
        for ((&a, &b), &c) in o0.iter().zip(o1).zip(o2) {
            self.vary.push(a);
            self.vary.push((b - a) * iw1);
            self.vary.push((c - a) * iw2);
        }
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
        let e = PreparedTri {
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
        };
        let edges = e.edges();
        let dzdx = ((e.z[1] - e.z[0]) * edges[1].a + (e.z[2] - e.z[0]) * edges[2].a) * inv_area;
        let dzdy = ((e.z[1] - e.z[0]) * edges[1].b + (e.z[2] - e.z[0]) * edges[2].b) * inv_area;
        let slope = dzdx.abs().max(dzdy.abs());
        let r = 1.0 / 16_777_216.0;
        state.polygon_offset_factor * slope + state.polygon_offset_units * r
    }
}
