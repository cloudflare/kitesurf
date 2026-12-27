// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Which gather a 4-quad kernel uses: POT shift/mask, or row-major NPOT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GatherKind {
    Pot,
    Npot,
}

/// Runtime gather selection for the outer 16-pixel drivers, so POT and NPOT share one copy.
#[inline(always)]
pub(super) fn gather_kind(pot: bool) -> GatherKind {
    if pot {
        GatherKind::Pot
    } else {
        GatherKind::Npot
    }
}

/// Resolves `levels[idx]` into `out` for the 4-quad kernels; false when the level does not
/// fit. Outlined so the divergent arm keeps no inlined dispatch in its frame.
#[inline(never)]
pub(super) fn fast_level_at_into<'a>(
    pot: bool,
    levels: &'a [MipLevel],
    idx: usize,
    state: &SamplerState,
    out: &mut Option<FastLevel<'a>>,
) -> bool {
    let Some(level) = levels.get(idx) else {
        return false;
    };
    match fast_level(gather_kind(pot), level, state) {
        Some(level) => {
            *out = Some(level);
            true
        }
        None => false,
    }
}

/// One level of `kind` resolved for the 4-quad kernels, or `None` when its storage or size
/// does not fit. Packed `Rgb8`/`Rgb565` levels resolve here on the same two gathers.
#[inline(always)]
pub(super) fn fast_level<'a>(
    kind: GatherKind,
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<FastLevel<'a>> {
    let u8l = match kind {
        GatherKind::Pot => pot_u8_linear(level, state).map(FastLevel::Pot),
        GatherKind::Npot => npot_u8_linear(level, state).map(FastLevel::Npot),
    };
    let packed = || {
        packed_level(level, state.wrap_s, state.wrap_t)
            .filter(|p| p.kind() == kind)
            .map(FastLevel::Packed)
    };
    u8l.or_else(packed)
}

/// One level on whichever gather fits it, or `None` for sRGB and storage without a kernel.
#[inline(always)]
pub(super) fn any_fast_level<'a>(
    level: &'a MipLevel,
    state: &SamplerState,
) -> Option<FastLevel<'a>> {
    if level.is_srgb() {
        return None;
    }
    match pot_u8_linear(level, state) {
        Some(pot) => Some(FastLevel::Pot(pot)),
        None => match npot_u8_linear(level, state) {
            Some(npot) => Some(FastLevel::Npot(npot)),
            None => packed_level(level, state.wrap_s, state.wrap_t).map(FastLevel::Packed),
        },
    }
}

/// A resolved level, dispatching the POT, NPOT and packed gathers behind one API.
#[derive(Clone, Copy)]
pub(super) enum FastLevel<'a> {
    Pot(PotLevel<'a>),
    Npot(NpotLevel<'a>),
    Packed(PackedLevel<'a>),
}

impl core::fmt::Debug for FastLevel<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("FastLevel").field(&self.kind()).finish()
    }
}

impl FastLevel<'_> {
    /// Which gather this level uses, for the 16-wide entry points.
    #[inline(always)]
    pub(super) fn kind(&self) -> GatherKind {
        match self {
            Self::Pot(_) => GatherKind::Pot,
            Self::Npot(_) => GatherKind::Npot,
            Self::Packed(p) => p.kind(),
        }
    }

    /// One level's color for every active quad with `filter`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quads(
        &self,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        out: &mut [Lane16; 4],
    ) {
        match (self, filter) {
            (Self::Pot(p), FilterMode::Linear) => {
                sample_u8_linear_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Pot(p), FilterMode::Nearest) => {
                sample_u8_nearest_pot_4quads(p.pixels, p.w, p.h, p.ws, p.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Linear) => {
                sample_u8_linear_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Npot(n), FilterMode::Nearest) => {
                sample_u8_nearest_npot_4quads(n.pixels, n.w, n.h, n.ws, n.wt, u, v, qm, out)
            }
            (Self::Packed(p), filter) => p.quads(filter, u, v, qm, out),
        }
    }

    /// One quad's color on this level with `filter`, for the two-level blend.
    #[inline(always)]
    pub(super) fn color(&self, filter: FilterMode, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match self {
            Self::Pot(p) => p.color(filter, u, v),
            Self::Npot(n) => n.color(filter, u, v),
            Self::Packed(p) => p.color(filter, u, v),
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
        match self {
            Self::Pot(p) => p.color_into(filter, u, v, out, q),
            Self::Npot(n) => n.color_into(filter, u, v, out, q),
            Self::Packed(p) => p.color_into(filter, u, v, out, q),
        }
    }
}

/// One resolved level's quad batch, outlined so callers keep no dispatch in their frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_quads(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    level.quads(filter, u, v, qm, out);
}

/// One quad's color on a resolved level, outlined so callers keep no dispatch in their frame.
#[inline(never)]
pub(super) fn fast_level_color(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
) -> [Lane4; 4] {
    level.color(filter, u, v)
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_color_into(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: Lane4,
    v: Lane4,
    out: &mut [Lane16; 4],
    q: usize,
) {
    level.color_into(filter, u, v, out, q);
}

/// One quad's color on a resolved level, writing quad `q` straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fast_level_color_into_at(
    level: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    level.color_into(filter, u.0[q], v.0[q], out, q);
}

/// Samples both levels of quad `q` and blends them straight into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_quad_two_levels(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    f: Lane4,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    let a = fast_level_color(low, filter, uq, vq);
    fast_level_color_into(high, filter, uq, vq, out, q);
    write_lerp_into(out, q, a, quad_color(out, q), f);
}

/// One blended quad of [`sample_2d_lod_16_fast_divergent`]: computes the LOD fraction and
/// blends the two resolved levels into `out`, so the group loop keeps no vectors or floats
/// live across the call.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_16_divergent_blend(
    low: &FastLevel<'_>,
    high: &FastLevel<'_>,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    clamped_lod: Lane4,
    q: usize,
    low_level: usize,
    max_f: f32,
    out: &mut [Lane16; 4],
) {
    let q = q & 3;
    let f = lod_quad_frac_clamped(clamped_lod, low_level, max_f);
    blend_quad_two_levels(low, high, filter, u, v, q, f, out);
}

/// Samples one resolved level of the `pot` gather for every active quad with `filter`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_fast_level_4quads(
    pot: bool,
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(level) = fast_level(gather_kind(pot), level, state) else {
        return false;
    };
    level.quads(filter, u, v, qm, out);
    true
}

/// A row stride in the target's tap vector form, so kernels hoist its splat out of the quad loop.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type RowWidth = v128;

/// Splats a row stride into the target's tap vector form.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn row_width(w: usize) -> RowWidth {
    i32x4_splat(w as i32)
}

/// Row-major tap offsets in the target's tap vector form: `y * w + x` per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn row_offset_taps_w(xs: Tap4, ys: Tap4, w: RowWidth) -> Tap4 {
    i32x4_add(i32x4_mul(ys, w), xs)
}

/// Gathers four compact depth texels at tap offsets, clamping to the non-empty slice.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn depth_gather(depth: &[f32], taps: Tap4, last: usize) -> Lane4 {
    Lane4::from_f32s(
        depth[tap_lane::<0>(taps).min(last)],
        depth[tap_lane::<1>(taps).min(last)],
        depth[tap_lane::<2>(taps).min(last)],
        depth[tap_lane::<3>(taps).min(last)],
    )
}

/// One float level's quads: every active quad goes through the scalar sampler, so each f32
/// and f16 format stays bit-exact to `sample_level` for any wrap, flip and non-finite UV.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_f32_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    let TexelData::F32(data) = &level.data else {
        return false;
    };
    let count = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if w == 0 || h == 0 || data.len() < count {
        return false;
    }
    sample_level_float_quads_into(level, state, filter, u, v, qm, out);
    true
}

/// One depth level's quads: every active quad goes through the scalar sampler, so each
/// filter, wrap, flip and non-finite UV stays bit-exact to `sample_level`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_depth_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let (w, h) = (level.width, level.height);
    let TexelData::Depth(data) = &level.data else {
        return false;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if w == 0 || h == 0 || data.len() < count {
        return false;
    }
    sample_level_float_quads_into(level, state, filter, u, v, qm, out);
    true
}

/// Every active quad of one level through the scalar sampler, keeping quads bit-exact.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_level_float_quads_into(
    level: &MipLevel,
    state: &SamplerState,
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
        sample_level_float_quad_into(
            level,
            &u.0[q].to_f32s(),
            &v.0[q].to_f32s(),
            filter,
            state.wrap_s,
            state.wrap_t,
            out,
            q,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gl_level(w: u32, h: u32, format: TexFormat, data: TexelData, flipped: bool) -> MipLevel {
        let data = if flipped {
            match data {
                TexelData::F32(f) => {
                    let mut rows = Vec::with_capacity(f.len());
                    let row = w as usize * 4;
                    for r in (0..h as usize).rev() {
                        rows.extend_from_slice(&f[r * row..(r + 1) * row]);
                    }
                    TexelData::F32(std::rc::Rc::new(rows))
                }
                TexelData::Depth(d) => {
                    let mut rows = Vec::with_capacity(d.len());
                    let row = w as usize;
                    for r in (0..h as usize).rev() {
                        rows.extend_from_slice(&d[r * row..(r + 1) * row]);
                    }
                    TexelData::Depth(std::rc::Rc::new(rows))
                }
                other => other,
            }
        } else {
            data
        };
        let mut level = MipLevel::new(w, h, 1, format, data);
        level.set_y_flipped(flipped);
        level
    }

    fn f32_texels(w: u32, h: u32) -> Vec<f32> {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[
                    ((x * 3 + y * 5) % 13) as f32 * 0.0625 - 0.25,
                    ((x + y * 2) % 7) as f32 * 0.125,
                    ((x * 5 + y) % 11) as f32 * 0.0625,
                    ((y * 3 + x) % 5) as f32 * 0.25,
                ]);
            }
        }
        data
    }

    fn depth_texels(w: u32, h: u32) -> Vec<f32> {
        (0..(w * h) as usize)
            .map(|i| ((i * 7) % 17) as f32 / 16.0)
            .collect()
    }

    fn quad_lanes(rows: [[f32; 4]; 4]) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_f32s(rows[q][0], rows[q][1], rows[q][2], rows[q][3])
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn assert_level_matches_scalar(
        level: &MipLevel,
        state: &SamplerState,
        filter: FilterMode,
        u: &Lane16,
        v: &Lane16,
        qm: u8,
        got: &[Lane16; 4],
        label: &str,
    ) {
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                for (c, channel) in got.iter().enumerate() {
                    assert_eq!(
                        channel.0[q].to_bits(),
                        [0u32; 4],
                        "{label} inactive q{q} c{c} was written"
                    );
                }
                continue;
            }
            let us = u.0[q].to_f32s();
            let vs = v.0[q].to_f32s();
            for l in 0..4 {
                let v_ref = if level.y_flipped() {
                    1.0 - vs[l]
                } else {
                    vs[l]
                };
                let want = sample_level(level, us[l], v_ref, filter, state.wrap_s, state.wrap_t);
                let got_lane = [
                    got[0].0[q].to_f32s()[l],
                    got[1].0[q].to_f32s()[l],
                    got[2].0[q].to_f32s()[l],
                    got[3].0[q].to_f32s()[l],
                ];
                for (c, (&got_c, &want_c)) in got_lane.iter().zip(&want).enumerate() {
                    assert_eq!(
                        got_c.to_bits(),
                        want_c.to_bits(),
                        "{label} q{q} l{l} c{c}: got {got_c} want {want_c}"
                    );
                }
            }
        }
    }

    /// F32 nearest clamp batches stay bit-exact to the scalar sampler across formats,
    /// flips, partial masks, and non-finite or out-of-range coordinates.
    #[test]
    fn f32_nearest_clamp_4quads_matches_scalar_for_formats_flip_and_edges() {
        let us = quad_lanes([
            [-0.5f32, 0.0, 0.25, 1.0],
            [1.5, 2.0, -1.0, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [0.75, 0.125, 0.875, 0.375],
        ]);
        let vs = quad_lanes([
            [0.0f32, 0.25, 1.0, -0.25],
            [0.5, 1.25, -1.5, 2.0],
            [0.5, 0.5, 0.5, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        ]);
        let us_repeat = quad_lanes([
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        let vs_repeat = quad_lanes([
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        for format in [TexFormat::Rgba32F, TexFormat::Rgba16F] {
            for (w, h) in [(8u32, 8u32), (5, 3)] {
                for flipped in [false, true] {
                    let level = gl_level(
                        w,
                        h,
                        format,
                        TexelData::F32(std::rc::Rc::new(f32_texels(w, h))),
                        flipped,
                    );
                    for (wrap, u, v) in [
                        (WrapMode::ClampToEdge, &us, &vs),
                        (WrapMode::Repeat, &us_repeat, &vs_repeat),
                    ] {
                        if wrap == WrapMode::Repeat && (w, h) != (8, 8) {
                            continue;
                        }
                        let state = SamplerState {
                            min_filter: FilterMode::Nearest,
                            mag_filter: FilterMode::Nearest,
                            mip_filter: MipFilterMode::None,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        for qm in [0xF, 0x5, 0x8, 0x1] {
                            let mut got = [Lane16::zero(); 4];
                            assert!(
                                sample_f32_level_4quads(
                                    &level,
                                    &state,
                                    FilterMode::Nearest,
                                    u,
                                    v,
                                    qm,
                                    &mut got
                                ),
                                "{format:?} {w}x{h} {wrap:?} flipped={flipped} qm={qm:#x}"
                            );
                            assert_level_matches_scalar(
                                &level,
                                &state,
                                FilterMode::Nearest,
                                u,
                                v,
                                qm,
                                &got,
                                &format!("f32 {format:?} {wrap:?} flipped={flipped} qm={qm:#x}"),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Depth clamp batches stay bit-exact to the scalar sampler across filters, flips,
    /// partial masks, and edge or non-finite coordinates.
    #[test]
    fn depth_clamp_4quads_matches_scalar_for_filters_flip_and_edges() {
        let us = quad_lanes([
            [-0.5f32, 0.0, 0.25, 1.0],
            [1.5, 2.0, -1.0, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
            [0.75, 0.125, 0.875, 0.375],
        ]);
        let vs = quad_lanes([
            [0.0f32, 0.25, 1.0, -0.25],
            [0.5, 1.25, -1.5, 2.0],
            [0.5, 0.5, 0.5, 0.5],
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0],
        ]);
        let us_repeat = quad_lanes([
            [0.13f32, 0.37, 0.61, 0.89],
            [0.02, 0.51, 0.99, 0.25],
            [-1.2, 1.7, 2.5, -3.9],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        let vs_repeat = quad_lanes([
            [0.21f32, 0.43, 0.67, 0.93],
            [0.99, 0.01, 0.5, 0.75],
            [1.3, -2.1, 0.0, 4.4],
            [0.5, 0.5, 0.5, 0.5],
        ]);
        for (w, h) in [(8u32, 8u32), (5, 3)] {
            for flipped in [false, true] {
                let level = gl_level(
                    w,
                    h,
                    TexFormat::Depth32F,
                    TexelData::Depth(std::rc::Rc::new(depth_texels(w, h))),
                    flipped,
                );
                for filter in [FilterMode::Nearest, FilterMode::Linear] {
                    for (wrap, u, v) in [
                        (WrapMode::ClampToEdge, &us, &vs),
                        (WrapMode::Repeat, &us_repeat, &vs_repeat),
                    ] {
                        if wrap == WrapMode::Repeat && (w, h) != (8, 8) {
                            continue;
                        }
                        let state = SamplerState {
                            min_filter: filter,
                            mag_filter: filter,
                            mip_filter: MipFilterMode::None,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        for qm in [0xF, 0x5, 0x8, 0x1] {
                            let mut got = [Lane16::zero(); 4];
                            assert!(
                                sample_depth_level_4quads(
                                    &level, &state, filter, u, v, qm, &mut got
                                ),
                                "{w}x{h} {filter:?} {wrap:?} flipped={flipped} qm={qm:#x}"
                            );
                            assert_level_matches_scalar(
                                &level,
                                &state,
                                filter,
                                u,
                                v,
                                qm,
                                &got,
                                &format!(
                                    "depth {w}x{h} {filter:?} {wrap:?} \
                                     flipped={flipped} qm={qm:#x}"
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}
