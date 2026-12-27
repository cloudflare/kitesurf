// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// A packed opaque texel source: `Rgb8`'s three bytes or `Rgb565`'s one word per texel.
pub(super) trait PackedTexel: Copy {
    /// One texel as the `[r, g, b, 255]` little-endian word the RGBA8 kernels blend.
    fn load_rgba8(&self, index: usize) -> u32;
}

/// `Rgb8` payload: three bytes per texel plus the trailing pad byte `pack_decoded` keeps.
#[derive(Clone, Copy)]
pub(super) struct Rgb8Slice<'a>(pub(super) &'a [u8]);

impl PackedTexel for Rgb8Slice<'_> {
    #[inline(always)]
    fn load_rgba8(&self, index: usize) -> u32 {
        let base = index * 3;
        // The pad byte keeps the fourth read in range for every texel of a whole payload.
        match self.0.get(base..base + 4) {
            Some(s) => u32::from_le_bytes([s[0], s[1], s[2], 0xff]),
            None => 0,
        }
    }
}

/// `Rgb565` payload, expanded through the same bit replication `read_texel_fmt` uses.
#[derive(Clone, Copy)]
pub(super) struct Rgb565Slice<'a>(pub(super) &'a [u16]);

impl PackedTexel for Rgb565Slice<'_> {
    #[inline(always)]
    fn load_rgba8(&self, index: usize) -> u32 {
        match self.0.get(index) {
            Some(&v) => u32::from_le_bytes([expand565_r(v), expand565_g(v), expand565_b(v), 0xff]),
            None => 0,
        }
    }
}

/// Reads one packed texel at an index inside the level as unnormalized `0..=255` lanes.
#[inline(always)]
pub(super) fn packed_lane_at<T: PackedTexel>(src: T, index: usize) -> Lane4 {
    Lane4::from_u8x4(src.load_rgba8(index).to_le_bytes())
}

/// Gathers the four masked tap words of one quad from a packed POT level.
#[inline(always)]
pub(super) fn packed_masked_taps<T: PackedTexel>(
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let (x0, x1, _) = x;
    let (y0, y1, _) = y;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Same index math as `masked_taps`: the scalar `& mask` proves each gather in bounds.
        let row0 = i32x4_shl(y0, w_shift);
        let row1 = i32x4_shl(y1, w_shift);
        let idx00 = tap_array(v128_or(row0, x0)).map(|i| i & mask);
        let idx10 = tap_array(v128_or(row0, x1)).map(|i| i & mask);
        let idx01 = tap_array(v128_or(row1, x0)).map(|i| i & mask);
        let idx11 = tap_array(v128_or(row1, x1)).map(|i| i & mask);
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            out.0[l] = src.load_rgba8(idx00[l]);
            out.1[l] = src.load_rgba8(idx10[l]);
            out.2[l] = src.load_rgba8(idx01[l]);
            out.3[l] = src.load_rgba8(idx11[l]);
        }
        out
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (x0, x1) = (tap_array(x0), tap_array(x1));
        let (y0, y1) = (tap_array(y0), tap_array(y1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            let r0 = (y0[l] << w_shift) & mask;
            let r1 = (y1[l] << w_shift) & mask;
            out.0[l] = src.load_rgba8((r0 | x0[l]) & mask);
            out.1[l] = src.load_rgba8((r0 | x1[l]) & mask);
            out.2[l] = src.load_rgba8((r1 | x0[l]) & mask);
            out.3[l] = src.load_rgba8((r1 | x1[l]) & mask);
        }
        out
    }
}

/// Gathers the four tap words of one quad at `row * w + col` from a packed NPOT level.
#[inline(always)]
pub(super) fn packed_row_taps<T: PackedTexel>(
    src: T,
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Mirrors `row_taps`: two multiplies and two adds replace 16 scalar products.
        let ws = i32x4_splat(w as i32);
        let row0 = i32x4_mul(y.0, ws);
        let row1 = i32x4_mul(y.1, ws);
        let idx00 = tap_array(i32x4_add(row0, x.0));
        let idx10 = tap_array(i32x4_add(row0, x.1));
        let idx01 = tap_array(i32x4_add(row1, x.0));
        let idx11 = tap_array(i32x4_add(row1, x.1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            out.0[l] = src.load_rgba8(idx00[l]);
            out.1[l] = src.load_rgba8(idx10[l]);
            out.2[l] = src.load_rgba8(idx01[l]);
            out.3[l] = src.load_rgba8(idx11[l]);
        }
        out
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let (x0, x1) = (tap_array(x.0), tap_array(x.1));
        let (y0, y1) = (tap_array(y.0), tap_array(y.1));
        let mut out = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
        for l in 0..4 {
            let (r0, r1) = (y0[l] * w, y1[l] * w);
            out.0[l] = src.load_rgba8(r0 + x0[l]);
            out.1[l] = src.load_rgba8(r0 + x1[l]);
            out.2[l] = src.load_rgba8(r1 + x0[l]);
            out.3[l] = src.load_rgba8(r1 + x1[l]);
        }
        out
    }
}

/// `blend_quad_masked` over a packed POT level, on the same TMU kernel.
#[inline(always)]
pub(super) fn packed_blend_masked<T: PackedTexel>(
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_masked_taps(src, w_shift, mask, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `packed_blend_masked` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_blend_masked_into<T: PackedTexel>(
    out: &mut [Lane16; 4],
    q: usize,
    src: T,
    w_shift: u32,
    mask: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_masked_taps(src, w_shift, mask, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// `blend_quad_npot` over a packed NPOT level, on the same TMU kernel.
#[inline(always)]
pub(super) fn packed_blend_npot<T: PackedTexel>(
    src: T,
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_row_taps(src, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

/// `packed_blend_npot` writing quad `q` straight into `out`, with no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_blend_npot_into<T: PackedTexel>(
    out: &mut [Lane16; 4],
    q: usize,
    src: T,
    w: usize,
    x: QuadAxis,
    y: QuadAxis,
) {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_row_taps(src, w, x, y);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    out[0].0[q] = px[0].mul(scale);
    out[1].0[q] = px[1].mul(scale);
    out[2].0[q] = px[2].mul(scale);
    out[3].0[q] = px[3].mul(scale);
}

/// Cold linear quad for a packed level: the f32 blend `sample_u8_general` uses.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_general<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let (x, y) = (axis_taps_4(ws, us, width), axis_taps_4(wt, vs, height));
    let (x0, x1, fx) = (tap_array(x.0), tap_array(x.1), x.2.to_f32s());
    let (y0, y1, fy) = (tap_array(y.0), tap_array(y.1), y.2.to_f32s());
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| {
        let (r0, r1) = (y0[l] * w, y1[l] * w);
        blend_rgba(
            packed_lane_at(src, r0 + x0[l]),
            packed_lane_at(src, r0 + x1[l]),
            packed_lane_at(src, r1 + x0[l]),
            packed_lane_at(src, r1 + x1[l]),
            fx[l],
            fy[l],
        )
    };
    let px = Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)]);
    core::array::from_fn(|c| px[c].mul(scale))
}

/// One quad's linear color from a packed POT level, on the batch's TMU leaf kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_pot_quad<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    match (fast_taps_lane(ws, u), fast_taps_lane(wt, v)) {
        (Some(x), Some(y)) if count != 0 => {
            packed_blend_masked(src, w.trailing_zeros(), count - 1, x, y)
        }
        _ => packed_general(
            src,
            w,
            ws.axis(),
            wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            ws.size(),
            wt.size(),
        ),
    }
}

/// `packed_linear_pot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_pot_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: FastWrap,
    wt: FastWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(out, q, packed_linear_pot_quad(src, w, height, u, v, ws, wt));
}

/// One quad's linear color from a packed NPOT level, on the same TMU leaf kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_npot_quad<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
) -> [Lane4; 4] {
    let count = w.saturating_mul(height as usize);
    match (fast_taps_axis(ws, u), fast_taps_axis(wt, v)) {
        (Some(x), Some(y)) if count != 0 => packed_blend_npot(src, w, x, y),
        _ => packed_general(src, w, ws, wt, u.to_f32s(), v.to_f32s(), w as u32, height),
    }
}

/// `packed_linear_npot_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_npot_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    height: u32,
    u: Lane4,
    v: Lane4,
    ws: AxisWrap,
    wt: AxisWrap,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(
        out,
        q,
        packed_linear_npot_quad(src, w, height, u, v, ws, wt),
    );
}

/// One quad's nearest color from a packed level; `nearest_tap_4` keeps the exact wrap.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_nearest_quad<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let xs = nearest_tap_4(ws, us, width);
    let ys = nearest_tap_4(wt, vs, height);
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| packed_lane_at(src, ys[l] * w + xs[l]).mul(scale);
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// `packed_nearest_quad` writing quad `q` straight into `out`, no color array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_nearest_quad_into<T: PackedTexel>(
    src: T,
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    write_quad_into(
        out,
        q,
        packed_nearest_quad(src, w, ws, wt, us, vs, width, height),
    );
}

/// 16-wide linear batch for a packed POT level, on the RGBA8 TMU kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_pot_4quads<T: PackedTexel>(
    level: &PackedPot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let shift = level.w.trailing_zeros();
    let mask = (level.w as usize) * (level.h as usize) - 1;
    // Both wrap rules are classified once per batch, so the loop only computes taps.
    let (rs, rt) = (TapRule::new(level.ws), TapRule::new(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_pot(rs, u.0[q]), fast_taps_pot(rt, v.0[q])) else {
            packed_linear_pot_quad_into(
                level.src,
                level.w as usize,
                level.h,
                u.0[q],
                v.0[q],
                level.ws,
                level.wt,
                out,
                q,
            );
            continue;
        };
        packed_blend_masked_into(out, q, level.src, shift, mask, x, y);
    }
}

/// 16-wide nearest batch for a packed POT level: one masked gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_nearest_pot_4quads<T: PackedTexel>(
    level: &PackedPot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let shift = level.w.trailing_zeros();
    let mask = (level.w as usize) * (level.h as usize) - 1;
    let scale = Lane4::splat_f32(INV_255);
    let (rs, rt) = (TapRule::new(level.ws), TapRule::new(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (nearest_tap4_pot(rs, u.0[q]), nearest_tap4_pot(rt, v.0[q]))
        else {
            packed_nearest_quad_into(
                level.src,
                level.w as usize,
                level.ws.axis(),
                level.wt.axis(),
                u.0[q].to_f32s(),
                v.0[q].to_f32s(),
                level.w,
                level.h,
                out,
                q,
            );
            continue;
        };
        let offsets = nearest_offsets(xs, ys, shift, mask);
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            px[l] = packed_lane_at(level.src, offsets[l]);
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

/// 16-wide linear batch for a packed NPOT level, on the same TMU kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_linear_npot_4quads<T: PackedTexel>(
    level: &PackedNpot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (fast_taps_rule(rs, u.0[q]), fast_taps_rule(rt, v.0[q])) else {
            packed_linear_npot_quad_into(
                level.src,
                level.w as usize,
                level.h,
                u.0[q],
                v.0[q],
                level.ws,
                level.wt,
                out,
                q,
            );
            continue;
        };
        packed_blend_npot_into(out, q, level.src, level.w as usize, x, y);
    }
}

/// 16-wide nearest batch for a packed NPOT level: one row-major gather per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_nearest_npot_4quads<T: PackedTexel>(
    level: &PackedNpot<T>,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let row = level.w as usize;
    let scale = Lane4::splat_f32(INV_255);
    let (rs, rt) = (TapRule::from_axis(level.ws), TapRule::from_axis(level.wt));
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (Some(xs), Some(ys)) = (nearest_rule_4(rs, u.0[q]), nearest_rule_4(rt, v.0[q])) else {
            packed_nearest_quad_into(
                level.src,
                row,
                level.ws,
                level.wt,
                u.0[q].to_f32s(),
                v.0[q].to_f32s(),
                level.w,
                level.h,
                out,
                q,
            );
            continue;
        };
        let (xs, ys) = (tap_array(xs), tap_array(ys));
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            px[l] = packed_lane_at(level.src, ys[l] * row + xs[l]);
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
}

/// A packed POT level: shift/mask gathers on the same fast wraps the U8 kernels use.
#[derive(Clone, Copy)]
pub(super) struct PackedPot<T: PackedTexel> {
    pub(super) src: T,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) ws: FastWrap,
    pub(super) wt: FastWrap,
}

impl<T: PackedTexel> PackedPot<T> {
    #[inline(always)]
    pub(super) fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_linear_pot_quad(self.src, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    #[inline(always)]
    pub(super) fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        packed_linear_pot_quad_into(
            self.src,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    #[inline(always)]
    pub(super) fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_nearest_quad(
            self.src,
            self.w as usize,
            self.ws.axis(),
            self.wt.axis(),
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    #[inline(always)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        match filter {
            FilterMode::Linear => packed_linear_pot_4quads(self, u, v, qm, out),
            FilterMode::Nearest => packed_nearest_pot_4quads(self, u, v, qm, out),
        }
    }
}

/// A packed NPOT level: row-major gathers with the exact wrap rules.
#[derive(Clone, Copy)]
pub(super) struct PackedNpot<T: PackedTexel> {
    pub(super) src: T,
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) ws: AxisWrap,
    pub(super) wt: AxisWrap,
}

impl<T: PackedTexel> PackedNpot<T> {
    #[inline(always)]
    pub(super) fn linear(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_linear_npot_quad(self.src, self.w as usize, self.h, u, v, self.ws, self.wt)
    }

    #[inline(always)]
    pub(super) fn linear_into(&self, u: Lane4, v: Lane4, out: &mut [Lane16; 4], q: usize) {
        packed_linear_npot_quad_into(
            self.src,
            self.w as usize,
            self.h,
            u,
            v,
            self.ws,
            self.wt,
            out,
            q,
        );
    }

    #[inline(always)]
    pub(super) fn nearest(&self, u: Lane4, v: Lane4) -> [Lane4; 4] {
        packed_nearest_quad(
            self.src,
            self.w as usize,
            self.ws,
            self.wt,
            u.to_f32s(),
            v.to_f32s(),
            self.w,
            self.h,
        )
    }

    #[inline(always)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        match filter {
            FilterMode::Linear => packed_linear_npot_4quads(self, u, v, qm, out),
            FilterMode::Nearest => packed_nearest_npot_4quads(self, u, v, qm, out),
        }
    }
}

/// A packed opaque level, dispatching the POT and NPOT gathers behind one API.
#[derive(Clone, Copy)]
pub(super) enum PackedLevel<'a> {
    Pot8(PackedPot<Rgb8Slice<'a>>),
    Npot8(PackedNpot<Rgb8Slice<'a>>),
    Pot565(PackedPot<Rgb565Slice<'a>>),
    Npot565(PackedNpot<Rgb565Slice<'a>>),
}

impl PackedLevel<'_> {
    /// Which gather this level uses, for the 16-wide entry points.
    #[inline(always)]
    pub(super) fn kind(&self) -> GatherKind {
        match self {
            Self::Pot8(_) | Self::Pot565(_) => GatherKind::Pot,
            Self::Npot8(_) | Self::Npot565(_) => GatherKind::Npot,
        }
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match (self, filter) {
            (Self::Pot8(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Pot8(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Npot8(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Npot8(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Pot565(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Pot565(p), FilterMode::Nearest) => p.nearest(u, v),
            (Self::Npot565(p), FilterMode::Linear) => p.linear(u, v),
            (Self::Npot565(p), FilterMode::Nearest) => p.nearest(u, v),
        }
    }

    /// `color` writing quad `q` straight into `out`, with no color array in between.
    #[inline(always)]
    pub(super) fn color_into(
        &self,
        filter: FilterMode,
        u: Lane4,
        v: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        match (self, filter) {
            (Self::Pot8(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Npot8(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Pot565(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            (Self::Npot565(p), FilterMode::Linear) => p.linear_into(u, v, out, q),
            _ => write_quad_into(out, q, self.color(filter, u, v)),
        }
    }

    /// One level's color for every active quad with `filter`.
    #[inline(always)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        match self {
            Self::Pot8(l) => l.quads(filter, u, v, qm, out),
            Self::Npot8(l) => l.quads(filter, u, v, qm, out),
            Self::Pot565(l) => l.quads(filter, u, v, qm, out),
            Self::Npot565(l) => l.quads(filter, u, v, qm, out),
        }
    }
}

/// Packed-level color for one quad from scalar lane arrays, outlined so the caller keeps
/// no lane vectors live across the packed dispatch.
#[inline(never)]
pub(super) fn packed_level_color_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> Option<[Lane4; 4]> {
    let packed = packed_level(level, wrap_s, wrap_t)?;
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    Some(packed.color(filter, u, v))
}

/// `packed_level_color_usvs` writing quad `q` straight into `out`; false when the level is
/// not packed.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn packed_level_color_into_usvs(
    level: &MipLevel,
    us: &[f32; 4],
    vs: &[f32; 4],
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some(packed) = packed_level(level, wrap_s, wrap_t) else {
        return false;
    };
    let u = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
    let v = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
    packed.color_into(filter, u, v, out, q);
    true
}

/// One packed `Rgb8`/`Rgb565` level, or `None` for any other storage, an sRGB tag or a
/// payload shorter than its dimensions. The pad byte keeps the `Rgb8` gathers in range.
#[inline(never)]
pub(super) fn packed_level<'a>(
    level: &'a MipLevel,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> Option<PackedLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 {
        return None;
    }
    let count = (w as usize).saturating_mul(h as usize);
    let pot = w.is_power_of_two() && h.is_power_of_two();
    let (ws, wt) = (axis_wrap(w, wrap_s), axis_wrap(h, wrap_t));
    match &level.data {
        TexelData::Rgb8(bytes) if bytes.len() > count.saturating_mul(3) => {
            let src = Rgb8Slice(bytes);
            if pot {
                let (fs, ft) = (FastWrap::new(ws)?, FastWrap::new(wt)?);
                Some(PackedLevel::Pot8(PackedPot {
                    src,
                    w,
                    h,
                    ws: fs,
                    wt: ft,
                }))
            } else {
                Some(PackedLevel::Npot8(PackedNpot { src, w, h, ws, wt }))
            }
        }
        TexelData::Rgb565(words) if words.len() >= count => {
            let src = Rgb565Slice(words);
            if pot {
                let (fs, ft) = (FastWrap::new(ws)?, FastWrap::new(wt)?);
                Some(PackedLevel::Pot565(PackedPot {
                    src,
                    w,
                    h,
                    ws: fs,
                    wt: ft,
                }))
            } else {
                Some(PackedLevel::Npot565(PackedNpot { src, w, h, ws, wt }))
            }
        }
        _ => None,
    }
}

/// Cold linear U8 path for NPOT repeat, mirror, and coordinates past the `i32` range.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_general(
    pixels: &[[u8; 4]],
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    blend_quad(
        pixels,
        w,
        axis_taps_4(ws, us, width),
        axis_taps_4(wt, vs, height),
    )
}

/// Nearest-neighbour U8 quad; `nearest_tap_4` keeps the exact scalar wrap for cold modes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_nearest_quad(
    pixels: &[[u8; 4]],
    w: usize,
    ws: AxisWrap,
    wt: AxisWrap,
    us: [f32; 4],
    vs: [f32; 4],
    width: u32,
    height: u32,
) -> [Lane4; 4] {
    let xs = nearest_tap_4(ws, us, width);
    let ys = nearest_tap_4(wt, vs, height);
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| fetch_u8_lane(pixels, ys[l] * w + xs[l]).mul(scale);
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// Reads one RGBA texel from a 4-byte-chunked buffer as unnormalized `0..=255` lanes.
#[inline(always)]
pub(super) fn fetch_u8_lane(pixels: &[[u8; 4]], index: usize) -> Lane4 {
    Lane4::from_u8x4(pixels.get(index).copied().unwrap_or([0; 4]))
}

/// Four integer texel indices and the in-bounds lane mask for one quad. Coordinates are
/// raw 32-bit integer lanes, so two unsigned compares (`ix < w`, `iy < h`) treat negative
/// lanes as huge and reject them, and an out-of-range lane gathers texel 0 and is masked off.
#[inline(always)]
pub(super) fn fetch_indices(x: Lane4, y: Lane4, w: usize, h: usize) -> ([usize; 4], Lane4) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let ix = x.0;
        let iy = y.0;
        let inb = v128_and(
            u32x4_lt(ix, u32x4_splat(w as u32)),
            u32x4_lt(iy, u32x4_splat(h as u32)),
        );
        // An out-of-range lane reads texel 0 and is zeroed by `inb` after the gather.
        let idx = v128_and(i32x4_add(i32x4_mul(iy, i32x4_splat(w as i32)), ix), inb);
        (tap_array(idx), Lane4(inb))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let xs = x.to_i32s();
        let ys = y.to_i32s();
        let mut idx = [0usize; 4];
        let mut mask = [0u32; 4];
        for l in 0..4 {
            let (ix, iy) = (i64::from(xs[l]), i64::from(ys[l]));
            if ix >= 0 && ix < w as i64 && iy >= 0 && iy < h as i64 {
                idx[l] = iy as usize * w + ix as usize;
                mask[l] = u32::MAX;
            }
        }
        (idx, Lane4(mask))
    }
}

/// Gathers one quad's four RGBA8 words, loading two when each row shares a texel and one
/// when all four agree: a row or column reduction quad then reads two texels, not four.
#[inline(always)]
pub(super) fn u8_word_clamped(pixels: &[[u8; 4]], index: usize, last: usize) -> u32 {
    u32::from_le_bytes(pixels[index.min(last)])
}

#[inline(always)]
pub(super) fn gather_u8_words(pixels: &[[u8; 4]], idx: [usize; 4]) -> [u32; 4] {
    // Callers pass a non-empty slice; clamping to its last index gives LLVM a local bound proof.
    let last = pixels.len() - 1;
    if idx[0] == idx[1] && idx[1] == idx[2] && idx[2] == idx[3] {
        let a = u8_word_clamped(pixels, idx[0], last);
        [a, a, a, a]
    } else if idx[0] == idx[1] && idx[2] == idx[3] {
        let a = u8_word_clamped(pixels, idx[0], last);
        let b = u8_word_clamped(pixels, idx[2], last);
        [a, a, b, b]
    } else {
        [
            u8_word_clamped(pixels, idx[0], last),
            u8_word_clamped(pixels, idx[1], last),
            u8_word_clamped(pixels, idx[2], last),
            u8_word_clamped(pixels, idx[3], last),
        ]
    }
}

/// One RGBA8 level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` outside `0..w x 0..h`.
#[inline(always)]
pub(super) fn texel_fetch_u8_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let words = gather_u8_words(pixels, idx);
    let scale = Lane4::splat_f32(INV_255);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Four RGBA8 words become the four channel vectors with one `vpand`/shift each, instead
        // of four `from_u8x4` chains plus an 8-shuffle transpose; the bytes are identical.
        let w4 = u32x4(words[0], words[1], words[2], words[3]);
        let byte = u32x4_splat(0xff);
        let channels = [
            v128_and(w4, byte),
            v128_and(u32x4_shr(w4, 8), byte),
            v128_and(u32x4_shr(w4, 16), byte),
            u32x4_shr(w4, 24),
        ];
        channels.map(|c| Lane4(f32x4_convert_u32x4(v128_and(c, inb.0))).mul(scale))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px = words.map(|word| Lane4::from_u8x4(word.to_le_bytes()));
        let quad = Lane4::transpose4(px);
        core::array::from_fn(|c| quad[c].and(inb).mul(scale))
    }
}

/// One sRGB RGBA8 level's four texels at integer `(x, y)`, decoded to linear RGBA and
/// `[0, 0, 0, 0]` outside `0..w x 0..h`.
#[inline(always)]
pub(super) fn texel_fetch_srgb_u8_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let words = gather_u8_words(pixels, idx);
    let px = words.map(|word| srgb_u8_to_lane4(word.to_le_bytes()));
    let quad = Lane4::transpose4(px);
    core::array::from_fn(|c| quad[c].and(inb))
}

/// One integer `U8` level's four texels at integer `(x, y)` as raw 32-bit integer lane
/// bits, `[0, 0, 0, 0]` outside `0..w x 0..h`.
#[inline(always)]
pub(super) fn texel_fetch_u8_int_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
    signed: bool,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let words = gather_u8_words(pixels, idx);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let w4 = u32x4(words[0], words[1], words[2], words[3]);
        if signed {
            let channels = [
                i32x4_shr(i32x4_shl(w4, 24), 24),
                i32x4_shr(i32x4_shl(w4, 16), 24),
                i32x4_shr(i32x4_shl(w4, 8), 24),
                i32x4_shr(w4, 24),
            ];
            channels.map(|c| Lane4(v128_and(c, inb.0)))
        } else {
            let byte = u32x4_splat(0xff);
            let channels = [
                v128_and(w4, byte),
                v128_and(u32x4_shr(w4, 8), byte),
                v128_and(u32x4_shr(w4, 16), byte),
                u32x4_shr(w4, 24),
            ];
            channels.map(|c| Lane4(v128_and(c, inb.0)))
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let px = words.map(|word| {
            let b = word.to_le_bytes();
            Lane4::from_f32s(
                u8_int_to_lane(b[0], signed),
                u8_int_to_lane(b[1], signed),
                u8_int_to_lane(b[2], signed),
                u8_int_to_lane(b[3], signed),
            )
        });
        let quad = Lane4::transpose4(px);
        core::array::from_fn(|c| quad[c].and(inb))
    }
}

/// One `R32F` level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` outside.
/// Callers pass a non-empty slice covering `w * h`.
#[inline(always)]
pub(super) fn texel_fetch_r32f_quad(
    data: &[f32],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let last = data.len() - 1;
    let r = Lane4::from_f32s(
        data[idx[0].min(last)],
        data[idx[1].min(last)],
        data[idx[2].min(last)],
        data[idx[3].min(last)],
    );
    [
        r.and(inb),
        Lane4::zero(),
        Lane4::zero(),
        Lane4::splat_f32(1.0).and(inb),
    ]
}

/// One `Rg32F` level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` outside.
/// Callers pass a non-empty slice covering `w * h`.
#[inline(always)]
pub(super) fn texel_fetch_rg32f_quad(
    pixels: &[[f32; 2]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let last = pixels.len() - 1;
    let p = [
        pixels[idx[0].min(last)],
        pixels[idx[1].min(last)],
        pixels[idx[2].min(last)],
        pixels[idx[3].min(last)],
    ];
    let r = Lane4::from_f32s(p[0][0], p[1][0], p[2][0], p[3][0]);
    let g = Lane4::from_f32s(p[0][1], p[1][1], p[2][1], p[3][1]);
    [
        r.and(inb),
        g.and(inb),
        Lane4::zero(),
        Lane4::splat_f32(1.0).and(inb),
    ]
}

#[inline(always)]
pub(super) fn f32_lane_clamped(pixels: &[[f32; 4]], index: usize, last: usize) -> Lane4 {
    let px = pixels[index.min(last)];
    Lane4::from_f32s(px[0], px[1], px[2], px[3])
}

/// Gathers one quad's four RGBA32F lanes directly into the transpose input.
#[inline(always)]
pub(super) fn gather_f32_lanes(pixels: &[[f32; 4]], idx: [usize; 4]) -> [Lane4; 4] {
    // Callers pass a non-empty slice; clamping to its last index gives LLVM a local bound proof.
    let last = pixels.len() - 1;
    [
        f32_lane_clamped(pixels, idx[0], last),
        f32_lane_clamped(pixels, idx[1], last),
        f32_lane_clamped(pixels, idx[2], last),
        f32_lane_clamped(pixels, idx[3], last),
    ]
}

/// One RGBA32F level's four texels at integer `(x, y)`, `[0, 0, 0, 0]` when outside.
#[inline(always)]
pub(super) fn texel_fetch_f32_quad(
    pixels: &[[f32; 4]],
    w: usize,
    h: usize,
    x: Lane4,
    y: Lane4,
) -> [Lane4; 4] {
    let (idx, inb) = fetch_indices(x, y, w, h);
    let quad = Lane4::transpose4(gather_f32_lanes(pixels, idx));
    core::array::from_fn(|c| quad[c].and(inb))
}

/// Zero-LOD RGBA8/sRGB fast path plus the varying-LOD and per-lane fallbacks for
/// [`BoundSamplers::texel_fetch_2d_16`]; outlined so the float fast path stays small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn texel_fetch_2d_16_other(
    tex: &Texture,
    levels: Option<&[MipLevel]>,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    zero_lod: bool,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if zero_lod {
        if let Some(level) = levels.and_then(|l| l.first()) {
            let w = level.width as usize;
            let h = level.height as usize;
            let count = w.saturating_mul(h);
            if !level.y_flipped() && count != 0 {
                match &level.data {
                    TexelData::U8(bytes) => {
                        if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                            if level.format.is_u8_integer() {
                                let signed = level.format.is_signed_integer();
                                for q in 0..4 {
                                    if qm & (1 << q) == 0 {
                                        continue;
                                    }
                                    let color = texel_fetch_u8_int_quad(
                                        pixels, w, h, x.0[q], y.0[q], signed,
                                    );
                                    write_quad_into(out, q, color);
                                }
                            } else {
                                let srgb = level.is_srgb();
                                for q in 0..4 {
                                    if qm & (1 << q) == 0 {
                                        continue;
                                    }
                                    let color = if srgb {
                                        texel_fetch_srgb_u8_quad(pixels, w, h, x.0[q], y.0[q])
                                    } else {
                                        texel_fetch_u8_quad(pixels, w, h, x.0[q], y.0[q])
                                    };
                                    write_quad_into(out, q, color);
                                }
                            }
                            return;
                        }
                    }
                    TexelData::R32F(data) if !level.is_srgb() => {
                        if let Some(values) = data.get(..count) {
                            for q in 0..4 {
                                if qm & (1 << q) == 0 {
                                    continue;
                                }
                                let color = texel_fetch_r32f_quad(values, w, h, x.0[q], y.0[q]);
                                write_quad_into(out, q, color);
                            }
                            return;
                        }
                    }
                    TexelData::Rg32F(data) if !level.is_srgb() => {
                        if let Some(pixels) = data.as_chunks::<2>().0.get(..count) {
                            for q in 0..4 {
                                if qm & (1 << q) == 0 {
                                    continue;
                                }
                                let color = texel_fetch_rg32f_quad(pixels, w, h, x.0[q], y.0[q]);
                                write_quad_into(out, q, color);
                            }
                            return;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if zero_lod {
        texel_fetch_2d_16_fallback(tex, levels, x, y, lod, qm, out);
        return;
    }
    texel_fetch_2d_16_fallback(tex, levels, x, y, lod, qm, out);
}

/// Varying-LOD and per-lane fallbacks for [`BoundSamplers::texel_fetch_2d_16`], outlined so the
/// zero-LOD format fast paths stay small.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn texel_fetch_2d_16_fallback(
    tex: &Texture,
    levels: Option<&[MipLevel]>,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    if let Some(levels) = levels {
        if levels.iter().all(|l| {
            matches!(l.data, TexelData::U8(_))
                && !l.is_srgb()
                && !l.y_flipped()
                && !l.format.is_u8_integer()
        }) && texel_fetch_2d_16_varying(levels, x, y, lod, qm, out)
        {
            return;
        }
    }
    texel_fetch_2d_lane_16(tex, x, y, lod, qm, out);
}

/// Cold per-lane `texelFetch` fallback for float storage, a missing level, or a varying LOD on
/// a non-U8 level. Outlined so the batched hot path keeps no scalar level walk inline.
#[cold]
#[inline(never)]
pub(super) fn texel_fetch_2d_lane_16(
    tex: &Texture,
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        write_quad_into(out, q, tex.texel_fetch_2d(x.0[q], y.0[q], lod.0[q]));
    }
}

/// Per-lane level select plus the zero-filled RGBA8 fetch for a varying LOD; false when a
/// selected level is not U8 storage.
#[cold]
#[inline(never)]
pub(super) fn texel_fetch_2d_16_varying(
    levels: &[MipLevel],
    x: &Lane16,
    y: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let scale = Lane4::splat_f32(INV_255);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let ls = lod.0[q].to_i32s();
        let xs = x.0[q].to_i32s();
        let ys = y.0[q].to_i32s();
        let mut px = [Lane4::zero(); 4];
        for l in 0..4 {
            let idx = if ls[l] < 0 {
                0
            } else {
                (ls[l] as usize).min(max)
            };
            let Some(level) = levels.get(idx) else {
                return false;
            };
            if level.format.is_u8_integer() {
                return false;
            }
            let TexelData::U8(bytes) = &level.data else {
                return false;
            };
            let (w, h) = (level.width as usize, level.height as usize);
            let ix = i64::from(xs[l]);
            let iy = i64::from(ys[l]);
            if ix >= 0 && ix < w as i64 && iy >= 0 && iy < h as i64 {
                px[l] = fetch_u8_lane(bytes.as_chunks::<4>().0, iy as usize * w + ix as usize);
            }
        }
        let quad = Lane4::transpose4(px);
        write_quad_into(out, q, core::array::from_fn(|c| quad[c].mul(scale)));
    }
    true
}

/// GL ES 2.0 §3.7.5 face selection; returns `(face, s, t)` in face-local coordinates.
pub(super) fn cube_face(rx: f32, ry: f32, rz: f32) -> (usize, f32, f32) {
    let ax = rx.abs();
    let ay = ry.abs();
    let az = rz.abs();
    let ma = ax.max(ay).max(az);
    if ma == 0.0 || !ma.is_finite() {
        return (0, 0.5, 0.5);
    }
    let (face, sc, tc) = if ax >= ay && ax >= az {
        if rx > 0.0 {
            (0, -rz, -ry)
        } else {
            (1, rz, -ry)
        }
    } else if ay >= az {
        if ry > 0.0 {
            (2, rx, rz)
        } else {
            (3, rx, -rz)
        }
    } else if rz > 0.0 {
        (4, rx, -ry)
    } else {
        (5, -rx, -ry)
    };
    (face, (sc / ma + 1.0) * 0.5, (tc / ma + 1.0) * 0.5)
}

/// `f32::max` lane-wise: a NaN operand yields the other one, as the scalar projection does.
#[allow(dead_code)]
#[inline(always)]
pub(super) fn max_num(a: Lane4, b: Lane4) -> Lane4 {
    // `Lane4::max` is `pmax` on wasm (`a < b ? b : a`), which returns `a` when `a` is NaN;
    // selecting `b` for a NaN `a` restores scalar `f32::max`.
    let m = a.max(b);
    Lane4::select(a.ne(a), b, m)
}

/// [`cube_face`] for four directions at once: `(face, s, t)` per lane, same bits as scalar.
#[allow(dead_code)]
#[inline(always)]
pub(super) fn cube_face_quad(x: Lane4, y: Lane4, z: Lane4) -> (Lane4, Lane4, Lane4) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let half = Lane4::splat_f32(0.5);
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let ma = max_num(max_num(ax, ay), az);
    let x_major = ax.ge(ay).and(ax.ge(az));
    let y_major = x_major.not().and(ay.ge(az));
    let (pos_x, pos_y, pos_z) = (x.gt(zero), y.gt(zero), z.gt(zero));
    // x: `(0, -rz, -ry)`/`(1, rz, -ry)`, y: `(2, rx, rz)`/`(3, rx, -rz)`,
    // z: `(4, rx, -ry)`/`(5, -rx, -ry)`, in the same priority order as the scalar table.
    let s = Lane4::select(
        x_major,
        Lane4::select(pos_x, z.neg(), z),
        Lane4::select(y_major, x, Lane4::select(pos_z, x, x.neg())),
    );
    let t = Lane4::select(
        x_major,
        y.neg(),
        Lane4::select(y_major, Lane4::select(pos_y, z, z.neg()), y.neg()),
    );
    let face = Lane4::select(
        x_major,
        Lane4::select(pos_x, zero, one),
        Lane4::select(
            y_major,
            Lane4::select(pos_y, Lane4::splat_f32(2.0), Lane4::splat_f32(3.0)),
            Lane4::select(pos_z, Lane4::splat_f32(4.0), Lane4::splat_f32(5.0)),
        ),
    );
    // A zero or non-finite major axis selects face 0 at the face centre.
    let bad = ma
        .eq(zero)
        .or(ma.ne(ma))
        .or(ma.eq(Lane4::splat_f32(f32::INFINITY)));
    let s = Lane4::select(bad, half, s.div(ma).add(one).mul(half));
    let t = Lane4::select(bad, half, t.div(ma).add(one).mul(half));
    (Lane4::select(bad, zero, face), s, t)
}

/// Face index from lane 0 of a [`cube_face_quad`] result, which is always `0..=5`.
#[inline(always)]
pub(super) fn cube_face_index(face: Lane4) -> usize {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let i = crate::math::trunc_i32_bounded_v128(face.0);
        i32x4_extract_lane::<0>(i) as usize
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        face.to_f32s()[0] as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_zero_lod_batch(
        level: MipLevel,
        xs: [[i32; 4]; 4],
        ys: [[i32; 4]; 4],
        active_quads: [bool; 4],
        label: &str,
    ) {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.faces[0].push(level);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, SamplerState::default()));
        let x = Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(xs[q].map(|v| v as u32))
        }));
        let y = Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(ys[q].map(|v| v as u32))
        }));
        let active = Lane16(core::array::from_fn(|q| {
            if active_quads[q] {
                Lane4::all_ones()
            } else {
                Lane4::zero()
            }
        }));
        let mut out = [Lane16::splat_f32(7.0); 4];
        bound.texel_fetch_2d_16(0, &x, &y, &Lane16::zero(), &active, &mut out);
        for (q, &is_active) in active_quads.iter().enumerate() {
            let want = if is_active {
                tex.texel_fetch_2d(x.0[q], y.0[q], Lane4::zero())
            } else {
                [Lane4::zero(); 4]
            };
            for c in 0..4 {
                assert_eq!(
                    out[c].0[q].to_bits(),
                    want[c].to_bits(),
                    "{label} q{q} c{c}"
                );
            }
        }
    }

    /// Zero-LOD batched `texelFetch` matches `Texture::texel_fetch_2d` bit for bit for
    /// `R32F`, `RG32F`, `RGBA8UI` and `RGBA8I`, including negative and out-of-bounds lanes.
    #[test]
    fn zero_lod_texel_fetch_matches_texture_for_compact_formats() {
        let xs = [
            [-1, 0, 2, 3],
            [1, 2, 0, 1],
            [0, 2, 1, 3],
            [i32::MAX, i32::MIN, 1, -7],
        ];
        let ys = [[0, 1, 0, 1], [1, 0, 2, 1], [0, 1, 0, 1], [2, 0, 1, -1]];
        let u8_bytes: Vec<u8> = (0..6u32)
            .flat_map(|i| {
                [
                    200u8.wrapping_add(i as u8 * 7),
                    (i * 40) as u8,
                    255 - i as u8,
                    i as u8,
                ]
            })
            .collect();
        for format in [TexFormat::Rgba8Ui, TexFormat::Rgba8I] {
            let level = MipLevel::new(3, 2, 1, format, TexelData::U8(Rc::new(u8_bytes.clone())));
            for active in [[true; 4], [true, false, true, false]] {
                check_zero_lod_batch(level.clone(), xs, ys, active, "u8 int");
            }
        }
        let r32f: Vec<f32> = (0..6u32)
            .map(|i| match i {
                2 => -0.0,
                5 => f32::from_bits(0x7fc0_1234),
                _ => i as f32 * 0.5 - 1.25,
            })
            .collect();
        let r_level = MipLevel::new(3, 2, 1, TexFormat::R32F, TexelData::R32F(r32f));
        for active in [[true; 4], [true, false, true, false]] {
            check_zero_lod_batch(r_level.clone(), xs, ys, active, "r32f");
        }
        let rg32f: Vec<f32> = (0..12u32)
            .map(|i| match i {
                3 => -0.0,
                11 => f32::from_bits(0x7fc0_4321),
                _ => i as f32 * 0.25 - 2.0,
            })
            .collect();
        let rg_level = MipLevel::new(3, 2, 1, TexFormat::Rg32F, TexelData::Rg32F(rg32f));
        for active in [[true; 4], [true, false, true, false]] {
            check_zero_lod_batch(rg_level.clone(), xs, ys, active, "rg32f");
        }
    }
}
