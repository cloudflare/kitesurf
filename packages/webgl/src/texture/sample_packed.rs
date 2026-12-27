// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// A packed opaque texel source: `Rgb8`'s three bytes or `Rgb565`'s one word per texel.
pub(super) trait PackedTexel: Copy {
    /// One texel as the `[r, g, b, 255]` little-endian word the RGBA8 kernels blend.
    fn load_rgba8(&self, index: usize) -> u32;
}

/// A packed opaque texel source: `Rgb8`'s three bytes or `Rgb565`'s one word per texel.
#[derive(Clone, Copy)]
pub(super) enum PackedSrc<'a> {
    Rgb8(&'a [u8]),
    Rgb565(&'a [u16]),
}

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

#[inline(always)]
pub(super) fn packed_lane_at(src: PackedSrc<'_>, index: usize) -> Lane4 {
    let word = match src {
        PackedSrc::Rgb8(bytes) => Rgb8Slice(bytes).load_rgba8(index),
        PackedSrc::Rgb565(words) => Rgb565Slice(words).load_rgba8(index),
    };
    Lane4::from_u8x4(word.to_le_bytes())
}

/// One quad's four corner texel words, with `index` mapping a column and a row tap to
/// a texel offset inside the level.
#[inline(always)]
fn packed_corner_words(
    src: PackedSrc<'_>,
    x: QuadAxis,
    y: QuadAxis,
    index: impl Fn(usize, usize) -> usize,
) -> ([u32; 4], [u32; 4], [u32; 4], [u32; 4]) {
    let (x0, x1) = (tap_array(x.0), tap_array(x.1));
    let (y0, y1) = (tap_array(y.0), tap_array(y.1));
    let load = |xs: usize, ys: usize| match src {
        PackedSrc::Rgb8(bytes) => Rgb8Slice(bytes).load_rgba8(index(xs, ys)),
        PackedSrc::Rgb565(words) => Rgb565Slice(words).load_rgba8(index(xs, ys)),
    };
    let mut words = ([0u32; 4], [0u32; 4], [0u32; 4], [0u32; 4]);
    for l in 0..4 {
        words.0[l] = load(x0[l], y0[l]);
        words.1[l] = load(x1[l], y0[l]);
        words.2[l] = load(x0[l], y1[l]);
        words.3[l] = load(x1[l], y1[l]);
    }
    words
}

/// `blend_quad_masked` over a packed level, on the same TMU kernel the U8 batch uses.
#[inline(always)]
fn packed_blend(
    src: PackedSrc<'_>,
    x: QuadAxis,
    y: QuadAxis,
    index: impl Fn(usize, usize) -> usize,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255_65536);
    let (p00, p10, p01, p11) = packed_corner_words(src, x, y, index);
    let px = bilerp_rgba8_quad(p00, p10, p01, p11, fixed_weights4(x.2), fixed_weights4(y.2));
    core::array::from_fn(|c| px[c].mul(scale))
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_general(
    src: PackedSrc<'_>,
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
    let scale = Lane4::splat_f32(INV_255);
    core::array::from_fn(|c| px[c].mul(scale))
}

/// One quad's nearest color from `nearest_tap_4` taps and an unnormalized texel loader.
#[inline(always)]
fn nearest_quad(
    xs: [usize; 4],
    ys: [usize; 4],
    w: usize,
    load: impl Fn(usize) -> Lane4,
) -> [Lane4; 4] {
    let scale = Lane4::splat_f32(INV_255);
    let lane = |l: usize| load(ys[l] * w + xs[l]).mul(scale);
    Lane4::transpose4([lane(0), lane(1), lane(2), lane(3)])
}

/// One quad's nearest color from a packed level; `nearest_tap_4` keeps the exact wrap.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn packed_nearest_quad(
    src: PackedSrc<'_>,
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
    nearest_quad(xs, ys, w, |i| packed_lane_at(src, i))
}

/// A packed opaque level: masked shift gathers for POT dims, row-major ones otherwise.
#[derive(Clone, Copy)]
pub(super) struct PackedLevel<'a> {
    src: PackedSrc<'a>,
    w: u32,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    pot: bool,
}

impl PackedLevel<'_> {
    /// Whether the packed gathers use the masked POT shift instead of a row stride.
    #[inline(always)]
    pub(super) fn kind(&self) -> GatherKind {
        if self.pot {
            GatherKind::Pot
        } else {
            GatherKind::Npot
        }
    }

    /// One quad's color for `filter`, through the TMU kernel on fast taps and the cold
    /// general kernels otherwise.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let (us, vs) = (u.to_f32s(), v.to_f32s());
        let (w, h) = (self.w, self.h);
        match filter {
            FilterMode::Linear => {
                if self.pot {
                    if let (Some(fs), Some(ft)) = (FastWrap::new(self.ws), FastWrap::new(self.wt)) {
                        if let (Some(x), Some(y)) = (fast_taps_lane(fs, u), fast_taps_lane(ft, v)) {
                            let shift = self.w.trailing_zeros();
                            let mask = (self.w as usize * self.h as usize) - 1;
                            return packed_blend(self.src, x, y, |xs, ys| {
                                ((ys << shift) | xs) & mask
                            });
                        }
                    }
                } else if let (Some(x), Some(y)) =
                    (fast_taps_axis(self.ws, u), fast_taps_axis(self.wt, v))
                {
                    let row = self.w as usize;
                    return packed_blend(self.src, x, y, |xs, ys| ys * row + xs);
                }
                packed_general(self.src, self.w as usize, self.ws, self.wt, us, vs, w, h)
            }
            FilterMode::Nearest => {
                packed_nearest_quad(self.src, self.w as usize, self.ws, self.wt, us, vs, w, h)
            }
        }
    }

    /// One quad's color written straight into `out[q]`.
    #[inline(always)]
    pub(super) fn color_into(
        &self,
        filter: FilterMode,
        u: Lane4,
        v: Lane4,
        out: &mut [Lane16; 4],
        q: usize,
    ) {
        write_quad_into(out, q, self.color(filter, u, v));
    }

    /// Every active quad of one 16-wide batch, one quad at a time.
    #[inline(never)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let color = self.color(filter, u.0[q], v.0[q]);
            write_quad_into(out, q, color);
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
    let Some(color) = packed_level_color_usvs(level, us, vs, filter, wrap_s, wrap_t) else {
        return false;
    };
    write_quad_into(out, q, color);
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
    let src = match &level.data {
        TexelData::Rgb8(bytes) if bytes.len() > count.saturating_mul(3) => PackedSrc::Rgb8(bytes),
        TexelData::Rgb565(words) if words.len() >= count => PackedSrc::Rgb565(words),
        _ => return None,
    };
    Some(PackedLevel {
        src,
        w,
        h,
        ws,
        wt,
        pot,
    })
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
    nearest_quad(xs, ys, w, |i| fetch_u8_lane(pixels, i))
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

/// Gathers one quad's four RGBA8 words, clamped to the slice's last index so LLVM keeps
/// a local bound proof.
#[inline(always)]
pub(super) fn u8_word_clamped(pixels: &[[u8; 4]], index: usize, last: usize) -> u32 {
    u32::from_le_bytes(pixels[index.min(last)])
}

#[inline(always)]
pub(super) fn gather_u8_words(pixels: &[[u8; 4]], idx: [usize; 4]) -> [u32; 4] {
    // Callers pass a non-empty slice.
    let last = pixels.len() - 1;
    idx.map(|i| u8_word_clamped(pixels, i, last))
}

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
    // Callers pass a non-empty slice; clamping gives LLVM a local bound proof.
    let last = pixels.len() - 1;
    let lanes = idx.map(|i| {
        let px = pixels[i.min(last)];
        Lane4::from_f32s(px[0], px[1], px[2], px[3])
    });
    let quad = Lane4::transpose4(lanes);
    core::array::from_fn(|c| quad[c].and(inb))
}

#[inline(always)]
fn write_fetch_4quads(qm: u8, out: &mut [Lane16; 4], fetch: impl Fn(usize) -> [Lane4; 4]) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        write_quad_into(out, q, fetch(q));
    }
}

/// Zero-LOD RGBA8/sRGB fast path plus the per-lane fallback.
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
                if let TexelData::U8(bytes) = &level.data {
                    if let Some(pixels) = bytes.as_chunks::<4>().0.get(..count) {
                        if !level.format.is_u8_integer() {
                            if level.is_srgb() {
                                write_fetch_4quads(qm, out, |q| {
                                    texel_fetch_srgb_u8_quad(pixels, w, h, x.0[q], y.0[q])
                                });
                            } else {
                                write_fetch_4quads(qm, out, |q| {
                                    texel_fetch_u8_quad(pixels, w, h, x.0[q], y.0[q])
                                });
                            }
                            return;
                        }
                    }
                }
            }
        }
    }
    texel_fetch_2d_lane_16(tex, x, y, lod, qm, out);
}

/// Cold per-lane `texelFetch` fallback for other formats and missing levels.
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
    write_fetch_4quads(qm, out, |q| tex.texel_fetch_2d(x.0[q], y.0[q], lod.0[q]));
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

/// [`cube_face`] for four directions at once: `(face, s, t)` per lane, same bits as scalar.
#[allow(dead_code)]
#[inline(always)]
pub(super) fn cube_face_quad(x: Lane4, y: Lane4, z: Lane4) -> (Lane4, Lane4, Lane4) {
    let (xs, ys, zs) = (x.to_f32s(), y.to_f32s(), z.to_f32s());
    let mut face = [0.0f32; 4];
    let mut s = [0.0f32; 4];
    let mut t = [0.0f32; 4];
    for l in 0..4 {
        let (f, sl, tl) = cube_face(xs[l], ys[l], zs[l]);
        face[l] = f as f32;
        s[l] = sl;
        t[l] = tl;
    }
    (
        Lane4::from_f32s(face[0], face[1], face[2], face[3]),
        Lane4::from_f32s(s[0], s[1], s[2], s[3]),
        Lane4::from_f32s(t[0], t[1], t[2], t[3]),
    )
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
