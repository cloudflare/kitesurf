// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-lane cube-map batches: project active quads once, then run the 4-quad POT or F32 kernels.

use super::*;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{u32x4_extend_high_u16x8, u64x2};

/// `cube_project_uniform` maps finite major axes to face-local `s`/`t` near `[0, 1]`;
/// lanes outside this bound are non-finite and keep the per-quad fallback.
const CUBE_FAST_COORD_LIMIT: f32 = 4.0;

/// Projects every active quad with `cube_project_uniform`, writing its face-local `s`/`t`
/// lanes into `s16`/`t16`. `None` when any active quad is cross-face or degenerate, lands
/// on a different face, or leaves the fast coordinate range.
#[inline(never)]
fn project_shared_face(
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    qm: u8,
    s16: &mut Lane16,
    t16: &mut Lane16,
) -> Option<usize> {
    let limit = Lane4::splat_f32(CUBE_FAST_COORD_LIMIT);
    let mut face: Option<usize> = None;
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let (face_lane, s, t) = cube_project_uniform(x.0[q], y.0[q], z.0[q])?;
        if !s.abs().lt(limit).mask_all() || !t.abs().lt(limit).mask_all() {
            return None;
        }
        let f = cube_face_index(face_lane);
        match face {
            Some(prev) if prev != f => return None,
            _ => face = Some(f),
        }
        s16.0[q] = s;
        t16.0[q] = t;
    }
    face
}

/// True when every active quad's four LINEAR taps stay strictly inside the face, so no
/// seamless remap or face-edge clamp is needed. 1×1 levels always fail and fall back.
fn cube_taps_interior(s: &Lane16, t: &Lane16, w: u32, h: u32, y_flipped: bool, qm: u8) -> bool {
    if w < 2 || h < 2 {
        return false;
    }
    if w.is_power_of_two() && h.is_power_of_two() {
        // POT scaling and the half-texel offset are exact, so compare `s`/`t` directly.
        let lo_s = Lane4::splat_f32(0.5 / w as f32);
        let hi_s = Lane4::splat_f32(1.0 - 0.5 / w as f32);
        let lo_t = Lane4::splat_f32(0.5 / h as f32);
        let hi_t = Lane4::splat_f32(1.0 - 0.5 / h as f32);
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let sq = s.0[q];
            if !sq.ge(lo_s).and(sq.lt(hi_s)).mask_all() {
                return false;
            }
            let tq = t.0[q];
            let lo_ok = if y_flipped { tq.gt(lo_t) } else { tq.ge(lo_t) };
            if !lo_ok.and(tq.lt(hi_t)).mask_all() {
                return false;
            }
        }
        return true;
    }
    let (wf, hf) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    let half = Lane4::splat_f32(0.5);
    let zero = Lane4::zero();
    let max_x0 = Lane4::splat_f32((w - 1) as f32);
    let max_y0 = Lane4::splat_f32((h - 1) as f32);
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let xf = s.0[q].mul(wf).sub(half);
        if !xf.ge(zero).and(xf.lt(max_x0)).mask_all() {
            return false;
        }
        let yf = t.0[q].mul(hf).sub(half);
        let mut y_ok = yf.ge(zero).and(yf.lt(max_y0));
        if y_flipped {
            y_ok = y_ok.and(yf.gt(zero));
        }
        if !y_ok.mask_all() {
            return false;
        }
    }
    true
}

/// Resolves an eligible POT RGBA8 cube level to its pixels for `filter`.
fn cube_pot_level_fast<'a>(
    level: &'a MipLevel,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
) -> Option<(&'a [[u8; 4]], u32, u32)> {
    if filter == FilterMode::Nearest && level.y_flipped() {
        return None;
    }
    let (pixels, w, h) = cube_pot_level(level)?;
    if filter == FilterMode::Linear && !cube_taps_interior(s, t, w, h, level.y_flipped(), qm) {
        return None;
    }
    Some((pixels, w, h))
}

/// A cube level resolved to its 4-quad kernel.
enum CubeFastLevel<'a> {
    PotU8 {
        pixels: &'a [[u8; 4]],
        w: u32,
        h: u32,
        y_flipped: bool,
    },
    Packed {
        level: PackedLevel<'a>,
        y_flipped: bool,
    },
    F32(&'a MipLevel),
}

/// Resolves an eligible cube level to its 4-quad kernel: POT RGBA8, then packed Rgb8/Rgb565,
/// then F32.
fn cube_fast_level<'a>(
    level: &'a MipLevel,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
) -> Option<CubeFastLevel<'a>> {
    if let Some((pixels, w, h)) = cube_pot_level_fast(level, filter, s, t, qm) {
        return Some(CubeFastLevel::PotU8 {
            pixels,
            w,
            h,
            y_flipped: level.y_flipped(),
        });
    }
    if matches!(&level.data, TexelData::Rgb8(_) | TexelData::Rgb565(_)) {
        if filter == FilterMode::Nearest && level.y_flipped() {
            return None;
        }
        if level.format.is_u8_integer() {
            return None;
        }
        let packed = packed_level(level, WrapMode::ClampToEdge, WrapMode::ClampToEdge)?;
        if filter == FilterMode::Linear
            && !cube_taps_interior(s, t, level.width, level.height, level.y_flipped(), qm)
        {
            return None;
        }
        return Some(CubeFastLevel::Packed {
            level: packed,
            y_flipped: level.y_flipped(),
        });
    }
    if cube_f32_level_eligible(level, filter, s, t, qm) {
        return Some(CubeFastLevel::F32(level));
    }
    None
}

/// Runs the 4-quad kernel for an already-resolved cube level.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_fast_level(
    fast: CubeFastLevel<'_>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    match fast {
        CubeFastLevel::PotU8 {
            pixels,
            w,
            h,
            y_flipped,
        } => {
            sample_cube_pot_level_pixels(pixels, w, h, y_flipped, filter, s, t, qm, out);
            true
        }
        CubeFastLevel::Packed { level, y_flipped } => {
            let flipped;
            let t = if y_flipped {
                flipped = Lane16::splat_f32(1.0).sub(*t);
                &flipped
            } else {
                t
            };
            level.quads(filter, s, t, qm, out);
            true
        }
        CubeFastLevel::F32(level) => {
            let clamped = cube_clamped_state(state);
            sample_f32_level_4quads(level, &clamped, filter, s, t, qm, out)
        }
    }
}

/// A resolved cube level kernel: the existing fast paths or the seamless padded border grid.
enum CubeLevelPlan<'a> {
    Fast(CubeFastLevel<'a>),
    Border { border: &'a CubeBorder, size: u32 },
}

/// Resolves a cube level to its fast kernel, or its seamless border grid under LINEAR.
#[allow(clippy::too_many_arguments)]
fn cube_level_plan<'a>(
    tex: &'a Texture,
    face: usize,
    level_idx: usize,
    level: &'a MipLevel,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
) -> Option<CubeLevelPlan<'a>> {
    if let Some(fast) = cube_fast_level(level, filter, s, t, qm) {
        return Some(CubeLevelPlan::Fast(fast));
    }
    if filter != FilterMode::Linear || level.y_flipped() {
        return None;
    }
    let border = tex.cube_border(face, level_idx)?;
    Some(CubeLevelPlan::Border {
        border,
        size: level.width,
    })
}

/// Safe mirror of `blend_cube_bordered` for the 4-quad path: `get` keeps every padded-grid read
/// panic-free so the bordered arm inlines into `sample_cube_plan` without panic stubs.
#[inline(always)]
fn blend_cube_bordered_safe(
    border: &CubeBorder,
    size: usize,
    x0: i32,
    y0: i32,
    a: f32,
    b: f32,
) -> Option<[f32; 4]> {
    let limit = size as i32;
    if !(-1..limit).contains(&x0) || !(-1..limit).contains(&y0) {
        return None;
    }
    let stride = size + 2;
    let i00 = (y0 + 1) as usize * stride + (x0 + 1) as usize;
    let i10 = i00 + 1;
    let i01 = i00 + stride;
    let i11 = i01 + 1;
    let a4 = Lane4::splat_f32(a);
    let b4 = Lane4::splat_f32(b);
    let blend = |c00: Lane4, c10: Lane4, c01: Lane4, c11: Lane4| {
        let top = c00.add(c10.sub(c00).mul(a4));
        let bot = c01.add(c11.sub(c01).mul(a4));
        top.add(bot.sub(top).mul(b4))
    };
    match border {
        CubeBorder::U8(texels) => {
            let slice = texels.get(..=i11)?;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            let (c00, c10, c01, c11) = {
                let pair = |lo: usize| -> Option<v128> {
                    let p0 = *slice.get(lo)?;
                    let p1 = *slice.get(lo + 1)?;
                    let w = u64::from(u32::from_le_bytes(p0))
                        | (u64::from(u32::from_le_bytes(p1)) << 32);
                    Some(u16x8_extend_low_u8x16(u64x2(w, 0)))
                };
                let (top, bot) = (pair(i00)?, pair(i01)?);
                let to_f32 = |u32s: v128| Lane4(f32x4_convert_u32x4(u32s));
                (
                    to_f32(u32x4_extend_low_u16x8(top)),
                    to_f32(u32x4_extend_high_u16x8(top)),
                    to_f32(u32x4_extend_low_u16x8(bot)),
                    to_f32(u32x4_extend_high_u16x8(bot)),
                )
            };
            #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
            let (c00, c10, c01, c11) = (
                Lane4::from_u8x4(*slice.get(i00)?),
                Lane4::from_u8x4(*slice.get(i10)?),
                Lane4::from_u8x4(*slice.get(i01)?),
                Lane4::from_u8x4(*slice.get(i11)?),
            );
            Some(
                blend(c00, c10, c01, c11)
                    .mul(Lane4::splat_f32(INV_255))
                    .to_f32s(),
            )
        }
        CubeBorder::Rgb565(words) => {
            let slice = words.get(..=i11)?;
            let load = |index: usize| -> Option<Lane4> {
                let word = *slice.get(index)?;
                Some(Lane4::from_f32s(
                    from_u8(expand565_r(word)),
                    from_u8(expand565_g(word)),
                    from_u8(expand565_b(word)),
                    1.0,
                ))
            };
            Some(blend(load(i00)?, load(i10)?, load(i01)?, load(i11)?).to_f32s())
        }
    }
}

/// Samples every active quad from the seamless padded border grid; leaves `out` clean on failure.
#[allow(clippy::too_many_arguments)]
fn sample_cube_bordered_level_4quads(
    border: &CubeBorder,
    size: u32,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let mut sampled = [Lane16::zero(); 4];
    let scale = size as f32;
    for (q, (&s_quad, &t_quad)) in s.0.iter().zip(t.0.iter()).enumerate() {
        if qm & (1 << q) == 0 {
            continue;
        }
        let ss = s_quad.to_f32s();
        let ts = t_quad.to_f32s();
        let mut colors = [[0.0f32; 4]; 4];
        for (slot, (&s_lane, &t_lane)) in colors.iter_mut().zip(ss.iter().zip(ts.iter())) {
            let xf = s_lane * scale - 0.5;
            let yf = t_lane * scale - 0.5;
            let (x0f, y0f) = (xf.floor(), yf.floor());
            let Some(c) = blend_cube_bordered_safe(
                border,
                size as usize,
                x0f as i32,
                y0f as i32,
                xf - x0f,
                yf - y0f,
            ) else {
                return false;
            };
            *slot = c;
        }
        let [r0, r1, r2, r3] = colors;
        let mut channel_lanes = [Lane4::zero(); 4];
        for (slot, ((&c0, &c1), (&c2, &c3))) in channel_lanes
            .iter_mut()
            .zip(r0.iter().zip(r1.iter()).zip(r2.iter().zip(r3.iter())))
        {
            *slot = Lane4::from_f32s(c0, c1, c2, c3);
        }
        write_quad_into(&mut sampled, q, channel_lanes);
    }
    for (out_chan, sampled_chan) in out.iter_mut().zip(sampled.iter()) {
        for (q, (dst, src)) in out_chan.0.iter_mut().zip(sampled_chan.0.iter()).enumerate() {
            if qm & (1 << q) != 0 {
                *dst = *src;
            }
        }
    }
    true
}

/// Samples all active quads for a resolved cube level plan.
#[allow(clippy::too_many_arguments)]
fn sample_cube_plan(
    plan: CubeLevelPlan<'_>,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    match plan {
        CubeLevelPlan::Fast(fast) => sample_cube_fast_level(fast, state, filter, s, t, qm, out),
        CubeLevelPlan::Border { border, size } => {
            sample_cube_bordered_level_4quads(border, size, s, t, qm, out)
        }
    }
}

/// Runs the POT RGBA8 4-quad kernel on an already-validated level, clamping at face edges.
#[allow(clippy::too_many_arguments)]
fn sample_cube_pot_level_pixels(
    pixels: &[[u8; 4]],
    w: u32,
    h: u32,
    y_flipped: bool,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let (Some(ws), Some(wt)) = (
        fast_wrap(w, WrapMode::ClampToEdge),
        fast_wrap(h, WrapMode::ClampToEdge),
    ) else {
        return;
    };
    let flipped;
    let t = if y_flipped {
        flipped = Lane16::splat_f32(1.0).sub(*t);
        &flipped
    } else {
        t
    };
    match filter {
        FilterMode::Linear => sample_u8_linear_pot_4quads(pixels, w, h, ws, wt, s, t, qm, out),
        FilterMode::Nearest => sample_u8_nearest_pot_4quads(pixels, w, h, ws, wt, s, t, qm, out),
    }
}

/// True when an F32 cube level can run its 4-quad kernel for `filter`.
fn cube_f32_level_eligible(
    level: &MipLevel,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
) -> bool {
    let (w, h) = (level.width, level.height);
    if w == 0 || h == 0 || level.is_srgb() {
        return false;
    }
    let TexelData::F32(data) = &level.data else {
        return false;
    };
    let count = (w as usize).saturating_mul(h as usize);
    if count == 0 || data.len() != count.saturating_mul(4) {
        return false;
    }
    if filter == FilterMode::Nearest && level.y_flipped() {
        return false;
    }
    if filter == FilterMode::Linear && !cube_taps_interior(s, t, w, h, level.y_flipped(), qm) {
        return false;
    }
    true
}

/// Cube-map-safe sampler state: cube filtering clamps to the face edge and ignores wraps.
#[inline(always)]
fn cube_clamped_state(state: &SamplerState) -> SamplerState {
    SamplerState {
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..*state
    }
}

/// Samples one cube face level for every active quad, falling back to its padded border grid.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_single_level_4quads(
    tex: &Texture,
    face: usize,
    level_idx: usize,
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    _allow_flipped_f32: bool,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(plan) = cube_level_plan(tex, face, level_idx, level, filter, s, t, qm) else {
        return false;
    };
    sample_cube_plan(plan, state, filter, s, t, qm, out)
}

/// Blends `high` over the low sample already in `out` with each quad's `a + (b - a) * f`,
/// matching `write_lerp_into` bit for bit.
#[inline(never)]
fn blend_cube_quads(out: &mut [Lane16; 4], high: &[Lane16; 4], qm: u8, frac: &[Lane4; 4]) {
    for (q, f) in frac.iter().enumerate() {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = *f;
        for c in 0..4 {
            let a = out[c].0[q];
            let b = high[c].0[q];
            out[c].0[q] = a.add(b.sub(a).mul(f));
        }
    }
}

/// True when every active quad's trilinear fraction is all zero.
#[inline(always)]
fn frac_zero_for_active(frac: &[Lane4; 4], qm: u8) -> bool {
    let zero = Lane4::zero();
    frac.iter()
        .enumerate()
        .all(|(q, f)| qm & (1 << q) == 0 || f.eq(zero).mask_all())
}

/// Samples `lo` and `hi` for every active quad in two 4-quad calls and blends with the
/// per-quad `frac`; checks both levels before writing `out` so a fallback leaves no partial
/// writes. An all-zero `frac` only samples `lo`, skipping an ineligible `hi` like 1x1 mips.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_two_levels_4quads(
    window: &[MipLevel],
    state: &SamplerState,
    filter: FilterMode,
    lo: usize,
    hi: usize,
    s: &Lane16,
    t: &Lane16,
    frac: &[Lane4; 4],
    qm: u8,
    _allow_flipped_f32: bool,
    tex: &Texture,
    face: usize,
    base: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(low) = window.get(lo) else {
        return false;
    };
    if frac_zero_for_active(frac, qm) {
        return sample_cube_single_level_4quads(
            tex,
            face,
            base + lo,
            low,
            state,
            filter,
            s,
            t,
            qm,
            _allow_flipped_f32,
            out,
        );
    }
    let Some(high) = window.get(hi) else {
        return false;
    };
    let Some(low_plan) = cube_level_plan(tex, face, base + lo, low, filter, s, t, qm) else {
        return false;
    };
    let Some(high_plan) = cube_level_plan(tex, face, base + hi, high, filter, s, t, qm) else {
        return false;
    };
    let mut high_out = [Lane16::zero(); 4];
    if !sample_cube_plan(high_plan, state, filter, s, t, qm, &mut high_out) {
        return false;
    }
    if !sample_cube_plan(low_plan, state, filter, s, t, qm, out) {
        return false;
    }
    blend_cube_quads(out, &high_out, qm, frac);
    true
}

/// Shared-face implicit-LOD kernel for quads already projected onto `face`; returns false
/// when the level, filter, or face taps need the scalar cross-face fallback.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit_single_face(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    s16: &Lane16,
    t16: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some((window, dims)) = tex.level_window(face, state) else {
        return false;
    };
    let base = tex.window_base_level(face, state);
    let (w, h) = dims;
    if w == 0 || h == 0 {
        return false;
    }
    let Some(first) = window.first() else {
        return false;
    };
    if state.mip_filter == MipFilterMode::None && state.min_filter == state.mag_filter {
        let filter = state.min_filter;
        return sample_cube_single_level_4quads(
            tex, face, base, first, state, filter, s16, t16, qm, false, out,
        );
    }
    let mag_rho_sq = state.mag_rho_sq();
    // Nearest mips with matching filters also route sub-half-level lanes to level 0.
    let level0_rho_sq_f = if state.mip_filter == MipFilterMode::Nearest
        && state.min_filter == state.mag_filter
        && state.max_lod >= 0.0
        && state.lod_bias < ZERO_RHO_LEVEL0_MAX_BIAS
    {
        let t = mag_rho_sq * LEVEL0_RHO_SQ_MARGIN;
        if t.is_finite() {
            t
        } else {
            mag_rho_sq
        }
    } else {
        mag_rho_sq
    };
    let level0_rho_sq = Lane4::splat_f32(level0_rho_sq_f);
    let mut magnified = state.min_lod <= 0.0;
    let mut rho_sq = [Lane4::zero(); 4];
    for (q, (slot, ((&xq, &yq), &zq))) in rho_sq
        .iter_mut()
        .zip(x.0.iter().zip(y.0.iter()).zip(z.0.iter()))
        .enumerate()
    {
        if qm & (1 << q) == 0 {
            continue;
        }
        let r = cube_face_analytic_rho_sq_quad(face, w, h, xq, yq, zq);
        magnified &= r.le(level0_rho_sq).mask_all();
        *slot = r;
    }
    if magnified {
        return sample_cube_single_level_4quads(
            tex,
            face,
            base,
            first,
            state,
            state.mag_filter,
            s16,
            t16,
            qm,
            false,
            out,
        );
    }
    let max = window.len().saturating_sub(1);
    if let Some(exp_offset) = nearest_mip_exp_offset(state, max) {
        let mut lvls = [[0u8; 4]; 4];
        for (q, (slot, &rho)) in lvls.iter_mut().zip(rho_sq.iter()).enumerate() {
            if qm & (1 << q) != 0 {
                *slot = nearest_mip_levels_lane4(rho, exp_offset, max);
            }
        }
        let first = (qm.trailing_zeros() as usize) & 3;
        let lvl0 = lvls
            .get(first)
            .and_then(|row| row.first())
            .copied()
            .unwrap_or(0);
        let uniform = lvls
            .iter()
            .enumerate()
            .all(|(q, l)| qm & (1 << q) == 0 || l.iter().all(|&v| v == lvl0));
        if uniform {
            if let Some(level) = window.get(lvl0 as usize) {
                return sample_cube_single_level_4quads(
                    tex,
                    face,
                    base + lvl0 as usize,
                    level,
                    state,
                    state.min_filter,
                    s16,
                    t16,
                    qm,
                    false,
                    out,
                );
            }
            return false;
        }
        let mut fallback_qm = qm;
        for (q, &l) in lvls.iter().enumerate() {
            let bit = 1u8 << q;
            if qm & bit == 0 {
                continue;
            }
            let [l0, l1, l2, l3] = l;
            if l0 != l1 || l0 != l2 || l0 != l3 {
                continue;
            }
            let Some(level) = window.get(l0 as usize) else {
                continue;
            };
            if sample_cube_single_level_4quads(
                tex,
                face,
                base + l0 as usize,
                level,
                state,
                state.min_filter,
                s16,
                t16,
                bit,
                false,
                out,
            ) {
                fallback_qm &= !bit;
            }
        }
        if fallback_qm == 0 {
            return true;
        }
        let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
        let half = Lane4::splat_f32(0.5);
        let bias = Lane4::splat_f32(state.lod_bias);
        let min_lod = Lane4::splat_f32(state.min_lod);
        let max_lod = Lane4::splat_f32(state.max_lod);
        let lods = Lane16(core::array::from_fn(|q| {
            if fallback_qm & (1 << q) == 0 {
                return Lane4::zero();
            }
            let Some(&rho) = rho_sq.get(q) else {
                return Lane4::zero();
            };
            rho.max(min_pos)
                .log2()
                .mul(half)
                .add(bias)
                .max(min_lod)
                .min(max_lod)
        }));
        sample_cube_divergent_quads(
            tex,
            window,
            state,
            face,
            base,
            x,
            y,
            z,
            s16,
            t16,
            &lods,
            fallback_qm,
            out,
        );
        return true;
    }
    let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
    let half = Lane4::splat_f32(0.5);
    let bias = Lane4::splat_f32(state.lod_bias);
    let min_lod = Lane4::splat_f32(state.min_lod);
    let max_lod = Lane4::splat_f32(state.max_lod);
    let lods = Lane16(core::array::from_fn(|q| {
        if qm & (1 << q) == 0 {
            return Lane4::zero();
        }
        let Some(&rho) = rho_sq.get(q) else {
            return Lane4::zero();
        };
        rho.max(min_pos)
            .log2()
            .mul(half)
            .add(bias)
            .max(min_lod)
            .min(max_lod)
    }));
    let mut frac = [Lane4::zero(); 4];
    let Some((filter, lo, hi)) = plan_cube_quads(&lods, state, max, qm, &mut frac) else {
        if (qm & (qm - 1)) != 0 {
            sample_cube_divergent_quads(
                tex, window, state, face, base, x, y, z, s16, t16, &lods, qm, out,
            );
            return true;
        }
        return false;
    };
    if lo == hi {
        let Some(level) = window.get(lo) else {
            return false;
        };
        return sample_cube_single_level_4quads(
            tex,
            face,
            base + lo,
            level,
            state,
            filter,
            s16,
            t16,
            qm,
            false,
            out,
        );
    }
    sample_cube_two_levels_4quads(
        window, state, filter, lo, hi, s16, t16, &frac, qm, false, tex, face, base, out,
    )
}

/// Implicit-LOD cube batch: one shared-face kernel, else per-quad kernels with scalar
/// fallback for quads that still cross a face seam.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    _lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if qm == 0 {
        return true;
    }
    let mut s16 = Lane16::zero();
    let mut t16 = Lane16::zero();
    if let Some(face) = project_shared_face(x, y, z, qm, &mut s16, &mut t16) {
        return cube_face16_implicit_single_face(tex, state, face, x, y, z, &s16, &t16, qm, out);
    }
    if qm.count_ones() <= 1 {
        return false;
    }
    let mut remaining_qm = qm;
    for q in 0..4 {
        let bit = 1u8 << q;
        if qm & bit == 0 {
            continue;
        }
        let Some(face) = project_shared_face(x, y, z, bit, &mut s16, &mut t16) else {
            continue;
        };
        if cube_face16_implicit_single_face(tex, state, face, x, y, z, &s16, &t16, bit, out) {
            remaining_qm &= !bit;
        }
    }
    if remaining_qm == qm {
        return false;
    }
    for q in 0..4 {
        let bit = 1u8 << q;
        if remaining_qm & bit == 0 {
            continue;
        }
        tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
    }
    true
}

/// Samples a shared-face batch whose active quads diverge in mip plan without re-projecting
/// or recomputing LOD; quads that straddle a mip boundary fall back to scalar per-lane sampling.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_divergent_quads(
    tex: &Texture,
    window: &[MipLevel],
    state: &SamplerState,
    face: usize,
    base: usize,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    s16: &Lane16,
    t16: &Lane16,
    lods: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let max = window.len().saturating_sub(1);
    let mut frac = [Lane4::zero(); 4];
    for q in 0..4 {
        let bit = 1u8 << q;
        if qm & bit == 0 {
            continue;
        }
        let plan = cube_lod_plan(&lods.0[q], state, max, &mut frac[q]);
        if plan != u32::MAX {
            let filter = if plan & (1 << 16) != 0 {
                state.mag_filter
            } else {
                state.min_filter
            };
            let lo = (plan & 0xff) as usize;
            let hi = ((plan >> 8) & 0xff) as usize;
            let ok = if lo == hi {
                window.get(lo).is_some_and(|level| {
                    sample_cube_single_level_4quads(
                        tex,
                        face,
                        base + lo,
                        level,
                        state,
                        filter,
                        s16,
                        t16,
                        bit,
                        false,
                        out,
                    )
                })
            } else {
                sample_cube_two_levels_4quads(
                    window, state, filter, lo, hi, s16, t16, &frac, bit, false, tex, face, base,
                    out,
                )
            };
            if ok {
                continue;
            }
        }
        tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
    }
}

/// Plans one quad's explicit-LOD sample, writing its blend fraction into `frac` and
/// returning packed `(mag_filter << 16) | (hi << 8) | lo`; `u32::MAX` when the quad
/// straddles `lod == 0` or a mip level.
#[inline(never)]
fn cube_lod_plan(lod: &Lane4, state: &SamplerState, max: usize, frac: &mut Lane4) -> u32 {
    let lod = *lod;
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let half = Lane4::splat_f32(0.5);
    let finite = lod.sub(lod).eq(zero);
    let clamped0 = lod
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        .max(zero);
    let clamped0 = Lane4::select(finite, clamped0, zero);
    let mag = clamped0.le(zero);
    let mag_all = mag.mask_all();
    // Mixed magnitude only splits filters under a linear mip filter or differing filters.
    if mag.mask_any()
        && !mag_all
        && (state.min_filter != state.mag_filter || state.mip_filter == MipFilterMode::Linear)
    {
        return u32::MAX;
    }
    let clamped = clamped0.min(Lane4::splat_f32(max as f32));
    let (lo, hi, f) = match state.mip_filter {
        _ if mag_all => (0usize, 0usize, zero),
        MipFilterMode::None => (0, 0, zero),
        MipFilterMode::Nearest => {
            let t0 = clamped.trunc();
            let f = clamped.sub(t0);
            let idx = t0.add(Lane4::select(f.ge(half), one, zero));
            let idx0 = (idx.to_f32s()[0] as usize).min(max);
            if !idx.eq(Lane4::splat_f32(idx0 as f32)).mask_all() {
                return u32::MAX;
            }
            (idx0, idx0, zero)
        }
        MipFilterMode::Linear => {
            let fl = clamped.floor();
            let lo0 = (fl.to_f32s()[0] as usize).min(max);
            if !fl.eq(Lane4::splat_f32(lo0 as f32)).mask_all() {
                return u32::MAX;
            }
            let f = clamped.sub(Lane4::splat_f32(lo0 as f32));
            (lo0, (lo0 + 1).min(max), f)
        }
    };
    *frac = f;
    (u32::from(mag_all) << 16) | ((hi as u32) << 8) | lo as u32
}

/// Plans every active quad's `(filter, lo, hi, frac)` from its LOD lanes; all active quads
/// must share the same `(filter, lo, hi)` plan, else `None` takes the scalar fallback.
#[inline(never)]
fn plan_cube_quads(
    lods: &Lane16,
    state: &SamplerState,
    max: usize,
    qm: u8,
    frac: &mut [Lane4; 4],
) -> Option<(FilterMode, usize, usize)> {
    let first = (qm.trailing_zeros() as usize) & 3;
    let lod0 = lods.0[first];
    let uniform_lod = (0..4).all(|q| qm & (1 << q) == 0 || lods.0[q].eq(lod0).mask_all());
    let mut packed = u32::MAX;
    if uniform_lod {
        let plan = cube_lod_plan(&lod0, state, max, &mut frac[first]);
        if plan == u32::MAX {
            return None;
        }
        packed = plan;
        let f = frac[first];
        for (q, slot) in frac.iter_mut().enumerate() {
            if qm & (1 << q) != 0 && q != first {
                *slot = f;
            }
        }
    } else {
        for (q, slot) in frac.iter_mut().enumerate() {
            if qm & (1 << q) == 0 {
                continue;
            }
            let plan = cube_lod_plan(&lods.0[q], state, max, slot);
            if plan == u32::MAX {
                return None;
            }
            if packed == u32::MAX {
                packed = plan;
            } else if packed != plan {
                return None;
            }
        }
    }
    if packed == u32::MAX {
        return None;
    }
    let filter = if packed & (1 << 16) != 0 {
        state.mag_filter
    } else {
        state.min_filter
    };
    let lo = (packed & 0xff) as usize;
    let hi = ((packed >> 8) & 0xff) as usize;
    Some((filter, lo, hi))
}

/// Explicit-LOD cube batch for one shared face and one shared `(filter, lo, hi)` plan.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_lod(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if qm == 0 {
        return true;
    }
    let Some(lod) = lod else {
        return false;
    };
    let mut s16 = Lane16::zero();
    let mut t16 = Lane16::zero();
    let Some(face) = project_shared_face(x, y, z, qm, &mut s16, &mut t16) else {
        return false;
    };
    let Some((window, _)) = tex.level_window(face, state) else {
        return false;
    };
    let base = tex.window_base_level(face, state);
    let max = window.len().saturating_sub(1);
    let mut frac = [Lane4::zero(); 4];
    let Some((filter, lo, hi)) = plan_cube_quads(lod, state, max, qm, &mut frac) else {
        return false;
    };
    if lo == hi {
        let Some(level) = window.get(lo) else {
            return false;
        };
        return sample_cube_single_level_4quads(
            tex,
            face,
            base + lo,
            level,
            state,
            filter,
            &s16,
            &t16,
            qm,
            true,
            out,
        );
    }
    sample_cube_two_levels_4quads(
        window, state, filter, lo, hi, &s16, &t16, &frac, qm, true, tex, face, base, out,
    )
}

/// One entry point for the implicit and explicit cube batches. Two entries per mode let a
/// runtime `qm` bit index the table so `wasm-opt -O3` cannot directize and inline the
/// batch bodies into `bound.rs`.
pub(super) type CubeFaceBatchFn = fn(
    &Texture,
    &SamplerState,
    &Lane16,
    &Lane16,
    &Lane16,
    Option<&Lane16>,
    u8,
    &mut [Lane16; 4],
) -> bool;

pub(super) static CUBE_FACE16_BATCH: [CubeFaceBatchFn; 4] = [
    cube_face16_implicit,
    cube_face16_implicit,
    cube_face16_lod,
    cube_face16_lod,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug)]
    enum FormatKind {
        U8,
        F32,
        Rgb8,
        Rgb565,
    }

    type QuadDirs = ([f32; 4], [f32; 4], [f32; 4]);

    fn make_cube(kind: FormatKind, size: u32, levels: usize) -> Texture {
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            let (mut w, mut h) = (size, size);
            for level in 0..levels {
                match kind {
                    FormatKind::U8 => {
                        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
                        for y in 0..h {
                            for x in 0..w {
                                let base =
                                    (x * 37 + y * 53 + face as u32 * 29 + level as u32 * 17) as u8;
                                bytes.extend_from_slice(&[
                                    base,
                                    base.wrapping_mul(3),
                                    base.wrapping_add(91),
                                    255,
                                ]);
                            }
                        }
                        tex.upload_2d(
                            face,
                            level,
                            w,
                            h,
                            TexFormat::Rgba8,
                            TexDataType::UnsignedByte,
                            Some(&bytes),
                            UnpackParams::default(),
                        )
                        .expect("u8 cube upload");
                    }
                    FormatKind::F32 => {
                        let mut vals = Vec::with_capacity((w * h * 4) as usize);
                        for y in 0..h {
                            for x in 0..w {
                                vals.extend_from_slice(&[
                                    ((x as i32 * 3 + y as i32 * 5 + face as i32 + level as i32) % 9)
                                        as f32
                                        * 0.125
                                        - 0.5,
                                    ((x as i32 + y as i32 * 2 + face as i32 * 3) % 7) as f32 * 0.25
                                        - 0.75,
                                    ((x as i32 * 2 + y as i32 + face as i32) % 5) as f32 * 0.5
                                        - 1.0,
                                    if (x + y + face as u32 + level as u32).is_multiple_of(3) {
                                        0.25
                                    } else {
                                        1.0
                                    },
                                ]);
                            }
                        }
                        tex.upload_rgba32f(face, level, w, h, &vals)
                            .expect("f32 cube upload");
                    }
                    FormatKind::Rgb8 | FormatKind::Rgb565 => {
                        let mut bytes = Vec::with_capacity((w * h * 4) as usize);
                        for y in 0..h {
                            for x in 0..w {
                                let base =
                                    (x * 37 + y * 53 + face as u32 * 29 + level as u32 * 17) as u8;
                                bytes.extend_from_slice(&[
                                    base,
                                    base.wrapping_mul(3),
                                    base.wrapping_add(91),
                                    255,
                                ]);
                            }
                        }
                        tex.upload_2d(
                            face,
                            level,
                            w,
                            h,
                            TexFormat::Rgba8,
                            TexDataType::UnsignedByte,
                            Some(&bytes),
                            UnpackParams::default(),
                        )
                        .expect("packed cube upload");
                        let lvl = &mut tex.faces[face][level];
                        let data = {
                            let TexelData::U8(u8s) = &lvl.data else {
                                panic!("packed cube upload should start as U8");
                            };
                            if matches!(kind, FormatKind::Rgb565) {
                                TexelData::Rgb565(
                                    u8s.chunks_exact(4)
                                        .map(|px| pack565(px[0], px[1], px[2]))
                                        .collect(),
                                )
                            } else {
                                let mut rgb = Vec::with_capacity(u8s.len() / 4 * 3 + 1);
                                for px in u8s.chunks_exact(4) {
                                    rgb.extend_from_slice(&px[..3]);
                                }
                                rgb.push(0);
                                TexelData::Rgb8(rgb)
                            }
                        };
                        lvl.data = data;
                    }
                }
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        tex.rebuild_cube_borders();
        tex
    }

    fn face_quad_dirs(face: usize, a: [f32; 4], b: [f32; 4]) -> QuadDirs {
        let mut xs = [0.0f32; 4];
        let mut ys = [0.0f32; 4];
        let mut zs = [0.0f32; 4];
        for lane in 0..4 {
            let (x, y, z) = match face {
                0 => (1.0, a[lane], b[lane]),
                1 => (-1.0, a[lane], b[lane]),
                2 => (a[lane], 1.0, b[lane]),
                3 => (a[lane], -1.0, b[lane]),
                4 => (a[lane], b[lane], 1.0),
                _ => (a[lane], b[lane], -1.0),
            };
            xs[lane] = x;
            ys[lane] = y;
            zs[lane] = z;
        }
        (xs, ys, zs)
    }

    fn same_face_quads(face: usize) -> [QuadDirs; 4] {
        [
            face_quad_dirs(face, [-0.25, 0.125, 0.5, -0.5], [-0.5, 0.25, -0.125, 0.375]),
            face_quad_dirs(
                face,
                [0.75, -0.875, 0.875, -0.75],
                [-0.625, 0.625, -0.75, 0.75],
            ),
            face_quad_dirs(face, [0.5, 0.25, -0.5, -0.25], [0.25, -0.5, 0.5, -0.25]),
            face_quad_dirs(face, [-0.1, 0.2, 0.3, -0.4], [0.4, -0.3, 0.2, -0.1]),
        ]
    }

    fn batch_lanes(quads: &[QuadDirs]) -> (Lane16, Lane16, Lane16) {
        let pick = |f: fn(&QuadDirs) -> [f32; 4]| {
            Lane16(core::array::from_fn(|q| {
                let a = f(&quads[q]);
                Lane4::from_f32s(a[0], a[1], a[2], a[3])
            }))
        };
        (pick(|q| q.0), pick(|q| q.1), pick(|q| q.2))
    }

    fn active_quads(mask: u8) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            if mask & (1 << q) != 0 {
                Lane4::all_ones()
            } else {
                Lane4::zero()
            }
        }))
    }

    fn per_quad_implicit(
        tex: &Texture,
        state: &SamplerState,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        qm: u8,
    ) -> [Lane16; 4] {
        let mut out = [Lane16::zero(); 4];
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], &mut out, q);
        }
        out
    }

    fn per_quad_lod(
        tex: &Texture,
        state: &SamplerState,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        qm: u8,
    ) -> [Lane16; 4] {
        let mut out = [Lane16::zero(); 4];
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            tex.sample_cube_lod_quad_into(state, x, y, z, lod, &mut out, q);
        }
        out
    }

    fn batch_tolerance(kind: FormatKind, state: &SamplerState) -> f32 {
        let linear =
            state.min_filter == FilterMode::Linear || state.mag_filter == FilterMode::Linear;
        match (kind, linear) {
            (FormatKind::U8 | FormatKind::Rgb8 | FormatKind::Rgb565, true) => 1.0 / 255.0,
            (FormatKind::U8 | FormatKind::Rgb8 | FormatKind::Rgb565, false) => 0.0,
            (FormatKind::F32, true) => 1e-5,
            (FormatKind::F32, false) => 0.0,
        }
    }

    fn assert_zero_out(out: &[Lane16; 4], ctx: &str) {
        for (c, channel) in out.iter().enumerate() {
            for (q, quad) in channel.0.iter().enumerate() {
                assert_eq!(quad.to_bits(), [0; 4], "{ctx} c{c} q{q}");
            }
        }
    }

    fn assert_batch_close(got: &[Lane16; 4], want: &[Lane16; 4], tol: f32, ctx: &str) {
        for c in 0..4 {
            for q in 0..4 {
                let (g, w) = (got[c].0[q].to_f32s(), want[c].0[q].to_f32s());
                let bits = (got[c].0[q].to_bits(), want[c].0[q].to_bits());
                for lane in 0..4 {
                    if tol == 0.0 {
                        assert_eq!(
                            bits.0[lane], bits.1[lane],
                            "{ctx} c{c} q{q} l{lane}: {} vs {}",
                            g[lane], w[lane]
                        );
                    } else {
                        let ok = (g[lane] - w[lane]).abs() <= tol
                            || (g[lane].is_nan() && w[lane].is_nan());
                        assert!(
                            ok,
                            "{ctx} c{c} q{q} l{lane}: {} vs {} (tol {tol})",
                            g[lane], w[lane]
                        );
                    }
                }
            }
        }
    }

    fn flip_level(level: &mut MipLevel) {
        let w = level.width as usize;
        let h = level.height as usize;
        match &mut level.data {
            TexelData::U8(data) => {
                let row = w * 4;
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            TexelData::F32(data) => {
                let data = std::rc::Rc::make_mut(data);
                let row = w * 4;
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            TexelData::Rgb8(data) => {
                let row = w * 3;
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            TexelData::Rgb565(data) => {
                let row = w;
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            _ => panic!("flip_level needs U8, F32, Rgb8, or Rgb565 storage"),
        }
        level.set_y_flipped(true);
    }

    #[test]
    fn implicit_cube_batches_match_per_quad() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
            (FormatKind::U8, make_cube(FormatKind::U8, 3, 2)),
        ];
        let masks = [0xFu8, 0x5, 0xA, 0x1, 0x8, 0xE];
        for (kind, tex) in &textures {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                for mip in [
                    MipFilterMode::None,
                    MipFilterMode::Nearest,
                    MipFilterMode::Linear,
                ] {
                    for (min_filter, mag_filter) in [
                        (FilterMode::Linear, FilterMode::Linear),
                        (FilterMode::Nearest, FilterMode::Nearest),
                        (FilterMode::Linear, FilterMode::Nearest),
                    ] {
                        let state = SamplerState {
                            min_filter,
                            mag_filter,
                            mip_filter: mip,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        let tol = batch_tolerance(*kind, &state);
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, tex, state));
                        for face in 0..6 {
                            let quads = same_face_quads(face);
                            let (x16, y16, z16) = batch_lanes(&quads);
                            for &mask in &masks {
                                let active = active_quads(mask);
                                let mut got = [Lane16::zero(); 4];
                                bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut got);
                                let want = per_quad_implicit(tex, &state, &x16, &y16, &z16, mask);
                                assert_batch_close(
                                    &got,
                                    &want,
                                    tol,
                                    &format!("implicit {kind:?} {state:?} f{face} m{mask:#x}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn explicit_lod_cube_batches_match_per_quad() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 8, 4)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
        ];
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.5),
            Lane16::splat_f32(4.0),
            Lane16::splat_f32(-0.5),
            Lane16::splat_f32(f32::NAN),
            Lane16::splat_f32(f32::INFINITY),
            Lane16([Lane4::from_f32s(0.4, 0.9, 1.2, 1.6); 4]),
            Lane16([
                Lane4::splat_f32(0.2),
                Lane4::splat_f32(0.3),
                Lane4::splat_f32(0.4),
                Lane4::splat_f32(0.5),
            ]),
        ];
        let masks = [0xFu8, 0x5, 0xA, 0x1, 0x8, 0xE];
        for (kind, tex) in &textures {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                for mip in [
                    MipFilterMode::None,
                    MipFilterMode::Nearest,
                    MipFilterMode::Linear,
                ] {
                    for (min_filter, mag_filter) in [
                        (FilterMode::Linear, FilterMode::Linear),
                        (FilterMode::Nearest, FilterMode::Nearest),
                        (FilterMode::Linear, FilterMode::Nearest),
                        (FilterMode::Nearest, FilterMode::Linear),
                    ] {
                        let state = SamplerState {
                            min_filter,
                            mag_filter,
                            mip_filter: mip,
                            wrap_s: wrap,
                            wrap_t: wrap,
                            ..SamplerState::default()
                        };
                        let tol = batch_tolerance(*kind, &state);
                        let mut bound = BoundSamplers::new();
                        assert!(bound.bind(0, tex, state));
                        for face in 0..6 {
                            let quads = same_face_quads(face);
                            let (x16, y16, z16) = batch_lanes(&quads);
                            for (li, lod) in lods.iter().enumerate() {
                                let mask = masks[(face + li) % masks.len()];
                                let active = active_quads(mask);
                                let mut got = [Lane16::zero(); 4];
                                bound.sample_cube_lod_16(
                                    0, &x16, &y16, &z16, lod, &active, &mut got,
                                );
                                let want = per_quad_lod(tex, &state, &x16, &y16, &z16, lod, mask);
                                assert_batch_close(
                                    &got,
                                    &want,
                                    tol,
                                    &format!("cubelod {kind:?} {state:?} f{face} l{li} m{mask:#x}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn interior_quads(face: usize) -> [QuadDirs; 4] {
        let quad = face_quad_dirs(face, [-0.25, 0.25, -0.25, 0.25], [-0.25, -0.25, 0.25, 0.25]);
        [quad; 4]
    }

    #[test]
    fn cube_batch_fast_paths_are_taken_for_uniform_batches() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 8, 4)),
            (FormatKind::F32, make_cube(FormatKind::F32, 8, 4)),
        ];
        for (kind, tex) in &textures {
            let single = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let quads = interior_quads(0);
            let (x16, y16, z16) = batch_lanes(&quads);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_implicit(tex, &single, &x16, &y16, &z16, None, 0xF, &mut out),
                "{kind:?} single-level implicit batch must take the fast path"
            );
            let linear = SamplerState {
                mip_filter: MipFilterMode::Linear,
                ..single
            };
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_implicit(tex, &linear, &x16, &y16, &z16, None, 0xF, &mut out),
                "{kind:?} mipmapped implicit batch must take the fast path"
            );
            for lod_value in [0.0f32, 0.5] {
                let lod = Lane16::splat_f32(lod_value);
                let mut out = [Lane16::zero(); 4];
                assert!(
                    cube_face16_lod(tex, &linear, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
                    "{kind:?} explicit-LOD {lod_value} batch must take the fast path"
                );
            }
            let per_quad_lod = Lane16([
                Lane4::splat_f32(0.2),
                Lane4::splat_f32(0.3),
                Lane4::splat_f32(0.4),
                Lane4::splat_f32(0.5),
            ]);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_lod(
                    tex,
                    &linear,
                    &x16,
                    &y16,
                    &z16,
                    Some(&per_quad_lod),
                    0xF,
                    &mut out
                ),
                "{kind:?} shared-level per-quad frac batch must take the fast path"
            );
        }
    }

    #[test]
    fn cube_integer_lod_four_skips_one_by_one_high_level() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 32, 6)),
            (FormatKind::F32, make_cube(FormatKind::F32, 32, 6)),
        ];
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let quads = interior_quads(0);
        let (x16, y16, z16) = batch_lanes(&quads);
        let lod = Lane16::splat_f32(4.0);
        let active = Lane16::all_ones();
        for (kind, tex) in &textures {
            let tol = batch_tolerance(*kind, &state);
            let mut fast = [Lane16::zero(); 4];
            assert!(
                cube_face16_lod(tex, &state, &x16, &y16, &z16, Some(&lod), 0xF, &mut fast),
                "{kind:?} integer LOD 4.0 batch must take the fast path"
            );
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            let mut got = [Lane16::zero(); 4];
            bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut got);
            assert_batch_close(&got, &fast, tol, &format!("{kind:?} integer LOD 4.0"));
            for q in 0..4 {
                let scalar = tex.sample_cube_lod(
                    &state,
                    x16.0[q],
                    y16.0[q],
                    z16.0[q],
                    Lane4::splat_f32(4.0),
                );
                for c in 0..4 {
                    let (g, w) = (got[c].0[q].to_f32s(), scalar[c].to_f32s());
                    for lane in 0..4 {
                        assert!(
                            (g[lane] - w[lane]).abs() <= tol,
                            "{kind:?} q{q} c{c} l{lane}: {} vs {}",
                            g[lane],
                            w[lane]
                        );
                    }
                }
            }
        }
        // Seamless borders keep a face edge inside the 4-quad batch.
        let edge = ([1.0f32; 4], [1.0f32; 4], [1.0f32; 4]);
        let (ex, ey, ez) = batch_lanes(&[edge; 4]);
        let tex = &textures[0].1;
        let mut out = [Lane16::zero(); 4];
        assert!(
            cube_face16_lod(tex, &state, &ex, &ey, &ez, Some(&lod), 0xF, &mut out),
            "bordered edge integer LOD 4.0 batch takes the fast path"
        );
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, state));
        bound.sample_cube_lod_16(0, &ex, &ey, &ez, &lod, &active, &mut out);
        let want = per_quad_lod(tex, &state, &ex, &ey, &ez, &lod, 0xF);
        assert_batch_close(&out, &want, 0.0, "edge integer LOD 4.0 matches scalar");
        // Negative control: without cached borders the edge still falls back cleanly.
        let mut plain = textures[0].1.clone();
        plain.clear_cube_borders();
        let mut out = [Lane16::zero(); 4];
        assert!(
            !cube_face16_lod(&plain, &state, &ex, &ey, &ez, Some(&lod), 0xF, &mut out),
            "unbordered edge integer LOD 4.0 batch must fall back"
        );
        assert_zero_out(&out, "rejected edge LOD leaves out clean");
    }

    #[test]
    fn cube_batch_negative_controls_match_per_quad() {
        let tex = make_cube(FormatKind::U8, 4, 3);
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let tol = batch_tolerance(FormatKind::U8, &state);
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let active = Lane16::all_ones();

        let seam = (
            [1.0, 0.5, 1.0, 0.25],
            [0.5, 1.0, 0.25, 1.0],
            [0.25, 0.25, 0.5, 0.5],
        );
        let zero = ([0.0f32; 4], [0.0f32; 4], [0.0f32; 4]);
        let mixed_faces = [
            face_quad_dirs(0, [-0.25, 0.125, 0.5, -0.5], [-0.5, 0.25, -0.125, 0.375]),
            face_quad_dirs(1, [-0.25, 0.125, 0.5, -0.5], [-0.5, 0.25, -0.125, 0.375]),
            face_quad_dirs(2, [-0.25, 0.125, 0.5, -0.5], [-0.5, 0.25, -0.125, 0.375]),
            face_quad_dirs(3, [-0.25, 0.125, 0.5, -0.5], [-0.5, 0.25, -0.125, 0.375]),
        ];
        let (mx, my, mz) = batch_lanes(&mixed_faces);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &mx, &my, &mz, &active, &mut out);
        assert_batch_close(
            &out,
            &per_quad_implicit(&tex, &state, &mx, &my, &mz, 0xF),
            tol,
            "mixed faces implicit",
        );
        assert!(!cube_face16_implicit(
            &tex,
            &state,
            &mx,
            &my,
            &mz,
            None,
            0xF,
            &mut [Lane16::zero(); 4]
        ));

        let straddling = [seam, seam, seam, seam];
        let (sx, sy, sz) = batch_lanes(&straddling);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &sx, &sy, &sz, &active, &mut out);
        assert_batch_close(
            &out,
            &per_quad_implicit(&tex, &state, &sx, &sy, &sz, 0xF),
            tol,
            "straddling implicit",
        );
        assert!(!cube_face16_implicit(
            &tex,
            &state,
            &sx,
            &sy,
            &sz,
            None,
            0xF,
            &mut [Lane16::zero(); 4]
        ));

        let degenerate = [same_face_quads(0)[0], zero, same_face_quads(0)[1], zero];
        let (dx, dy, dz) = batch_lanes(&degenerate);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &dx, &dy, &dz, &active, &mut out);
        assert_batch_close(
            &out,
            &per_quad_implicit(&tex, &state, &dx, &dy, &dz, 0xF),
            tol,
            "degenerate implicit",
        );

        let quads = same_face_quads(0);
        let (qx, qy, qz) = batch_lanes(&quads);
        let mixed_lod = Lane16([
            Lane4::splat_f32(0.5),
            Lane4::splat_f32(1.5),
            Lane4::splat_f32(2.5),
            Lane4::splat_f32(0.0),
        ]);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_lod_16(0, &qx, &qy, &qz, &mixed_lod, &active, &mut out);
        assert_batch_close(
            &out,
            &per_quad_lod(&tex, &state, &qx, &qy, &qz, &mixed_lod, 0xF),
            tol,
            "mixed lod",
        );
        assert!(!cube_face16_lod(
            &tex,
            &state,
            &qx,
            &qy,
            &qz,
            Some(&mixed_lod),
            0xF,
            &mut [Lane16::zero(); 4]
        ));

        // Inactive quads with cross-face and degenerate directions stay zeroed.
        let inactive_garbage = [quads[0], seam, zero, seam];
        let (gx, gy, gz) = batch_lanes(&inactive_garbage);
        let only_first = active_quads(0x1);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &gx, &gy, &gz, &only_first, &mut out);
        assert_batch_close(
            &out,
            &per_quad_implicit(&tex, &state, &gx, &gy, &gz, 0x1),
            tol,
            "inactive garbage",
        );

        // A partially active lane samples its whole quad and leaves the rest zeroed.
        let mut act = [Lane4::zero(); 4];
        act[2] = Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero());
        let partial = Lane16(act);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &qx, &qy, &qz, &partial, &mut out);
        assert_batch_close(
            &out,
            &per_quad_implicit(&tex, &state, &qx, &qy, &qz, 0x4),
            tol,
            "partial lane",
        );
    }

    #[test]
    fn mixed_face_implicit_batch_matches_per_quad() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 8, 4)),
            (FormatKind::F32, make_cube(FormatKind::F32, 8, 4)),
        ];
        let states = [
            SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
            SamplerState {
                min_filter: FilterMode::Nearest,
                mag_filter: FilterMode::Nearest,
                mip_filter: MipFilterMode::None,
                wrap_s: WrapMode::ClampToEdge,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            },
        ];
        let x_quads = interior_quads(0);
        let z_quad = interior_quads(4)[0];
        let seam: QuadDirs = (
            [1.0, 0.5, 1.0, 0.25],
            [0.5, 1.0, 0.25, 1.0],
            [0.25, 0.25, 0.5, 0.5],
        );
        let batches = [
            (
                "three +X quads and one +Z quad",
                [x_quads[0], x_quads[1], x_quads[2], z_quad],
            ),
            (
                "three +X quads and one seam quad",
                [x_quads[0], x_quads[1], x_quads[2], seam],
            ),
        ];
        for (kind, tex) in &textures {
            for state in &states {
                let tol = batch_tolerance(*kind, state);
                for (label, quads) in batches {
                    let (x16, y16, z16) = batch_lanes(&quads);
                    let mut fast = [Lane16::zero(); 4];
                    assert!(
                        cube_face16_implicit(tex, state, &x16, &y16, &z16, None, 0xF, &mut fast),
                        "{kind:?} {state:?} {label} implicit batch must take the fast path"
                    );
                    let want = per_quad_implicit(tex, state, &x16, &y16, &z16, 0xF);
                    assert_batch_close(
                        &fast,
                        &want,
                        tol,
                        &format!("{kind:?} {state:?} {label} implicit"),
                    );
                }
            }
        }
    }

    #[test]
    fn cube_batch_y_flipped_levels_match_per_quad() {
        for (kind, mut tex) in [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
        ] {
            for level in &mut tex.faces[2] {
                flip_level(level);
            }
            flip_level(&mut tex.faces[4][1]);
            let state = SamplerState {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                mip_filter: MipFilterMode::Linear,
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::ClampToEdge,
                ..SamplerState::default()
            };
            let tol = batch_tolerance(kind, &state);
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for face in 0..6 {
                let quads = [same_face_quads(face)[0]; 4];
                let (x, y, z) = batch_lanes(&quads);
                let active = Lane16::all_ones();
                let mut got = [Lane16::zero(); 4];
                bound.sample_cube_16(0, &x, &y, &z, &active, &mut got);
                let want = per_quad_implicit(&tex, &state, &x, &y, &z, 0xF);
                assert_batch_close(
                    &got,
                    &want,
                    tol,
                    &format!("flipped implicit {kind:?} face {face}"),
                );
                let lod = Lane16::splat_f32(1.5);
                let mut got = [Lane16::zero(); 4];
                bound.sample_cube_lod_16(0, &x, &y, &z, &lod, &active, &mut got);
                let want = per_quad_lod(&tex, &state, &x, &y, &z, &lod, 0xF);
                assert_batch_close(
                    &got,
                    &want,
                    tol,
                    &format!("flipped lod {kind:?} face {face}"),
                );
            }
        }
    }

    fn colored_cube_levels(size: u32, levels: usize) -> Texture {
        let colors = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 255, 255],
            [0, 255, 255, 255],
        ];
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for (face, color) in colors.iter().enumerate() {
            let (mut w, mut h) = (size, size);
            for level in 0..levels {
                let bytes = color.repeat((w * h) as usize);
                tex.upload_2d(
                    face,
                    level,
                    w,
                    h,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("colored cube upload");
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
        tex
    }

    #[test]
    fn cube_linear_seam_taps_take_bordered_fast_path() {
        let tex = colored_cube_levels(8, 4);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let active = Lane16::all_ones();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, linear));
        let mut plain = tex.clone();
        plain.clear_cube_borders();
        let y = [-0.25, 0.25, -0.25, 0.25];
        let quads = [
            // +X face: s = (1 - z) / 2 is 0 at z = 1 and 1 at z = -1, both seams.
            ([1.0; 4], y, [1.0; 4]),
            ([1.0; 4], y, [-1.0; 4]),
            // A face corner: s = t = 0, where one tap is missing.
            ([1.0; 4], [1.0; 4], [1.0; 4]),
        ];
        let expected = [
            [1.0f32, 0.0, 0.5, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [2.0 / 3.0, 0.0, 2.0 / 3.0, 1.0],
        ];
        for (quad, want_color) in quads.into_iter().zip(expected) {
            let (x16, y16, z16) = batch_lanes(&[quad; 4]);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_implicit(&tex, &linear, &x16, &y16, &z16, None, 0xF, &mut out),
                "bordered seam implicit takes the fast path"
            );
            bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
            let want = per_quad_implicit(&tex, &linear, &x16, &y16, &z16, 0xF);
            assert_batch_close(&out, &want, 0.0, "seam implicit matches scalar");
            for ch in 0..4 {
                assert!(
                    (out[ch].0[0].to_f32s()[0] - want_color[ch]).abs() < 1e-4,
                    "{quad:?} ch{ch}: {:?} vs {want_color:?}",
                    out[ch].0[0].to_f32s()
                );
            }
            let lod = Lane16::splat_f32(0.0);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_lod(&tex, &linear, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
                "bordered seam explicit lod takes the fast path"
            );
            bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut out);
            let want = per_quad_lod(&tex, &linear, &x16, &y16, &z16, &lod, 0xF);
            assert_batch_close(&out, &want, 0.0, "seam lod matches scalar");
            for ch in 0..4 {
                assert!(
                    (out[ch].0[0].to_f32s()[0] - want_color[ch]).abs() < 1e-4,
                    "seam lod {quad:?} ch{ch}: {:?} vs {want_color:?}",
                    out[ch].0[0].to_f32s()
                );
            }
            // Negative control: without cached borders the seam still falls back cleanly.
            let mut plain_out = [Lane16::zero(); 4];
            assert!(
                !cube_face16_implicit(&plain, &linear, &x16, &y16, &z16, None, 0xF, &mut plain_out),
                "unbordered seam implicit must fall back"
            );
            assert_zero_out(&plain_out, "unbordered seam implicit leaves out clean");
            let mut plain_lod = [Lane16::zero(); 4];
            assert!(
                !cube_face16_lod(
                    &plain,
                    &linear,
                    &x16,
                    &y16,
                    &z16,
                    Some(&lod),
                    0xF,
                    &mut plain_lod
                ),
                "unbordered seam explicit lod must fall back"
            );
            assert_zero_out(&plain_lod, "unbordered seam lod leaves out clean");
        }
    }

    #[test]
    fn cube_linear_one_by_one_mips_take_bordered_fast_path() {
        let tex = colored_cube_levels(8, 4);
        let tol = 1.0 / 255.0;
        let active = Lane16::all_ones();
        let (x16, y16, z16) = batch_lanes(&interior_quads(0));
        let base3 = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            base_level: 3,
            ..SamplerState::default()
        };
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, base3));
        let mut out = [Lane16::zero(); 4];
        assert!(
            cube_face16_implicit(&tex, &base3, &x16, &y16, &z16, None, 0xF, &mut out),
            "bordered 1x1 implicit batch takes the fast path"
        );
        bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
        let want = per_quad_implicit(&tex, &base3, &x16, &y16, &z16, 0xF);
        assert_batch_close(&out, &want, tol, "1x1 implicit matches scalar");
        assert!(
            out[2].0[0].to_f32s()[0] > 0.0,
            "1x1 seam tap blends a neighbor face"
        );
        let lod = Lane16::splat_f32(0.0);
        let mut out = [Lane16::zero(); 4];
        assert!(
            cube_face16_lod(&tex, &base3, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
            "bordered 1x1 explicit lod takes the fast path"
        );
        bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut out);
        let want = per_quad_lod(&tex, &base3, &x16, &y16, &z16, &lod, 0xF);
        assert_batch_close(&out, &want, tol, "1x1 lod matches scalar");

        // Mip LOD 2.5 selects 2x2 low and 1x1 high; both take the fast/border kernels.
        let linear_mip = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let lod = Lane16::splat_f32(2.5);
        let mut out = [Lane16::zero(); 4];
        assert!(
            cube_face16_lod(
                &tex,
                &linear_mip,
                &x16,
                &y16,
                &z16,
                Some(&lod),
                0xF,
                &mut out
            ),
            "bordered 1x1 mip lod takes the fast path"
        );
        let mut bound_mip = BoundSamplers::new();
        assert!(bound_mip.bind(0, &tex, linear_mip));
        bound_mip.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut out);
        let want = per_quad_lod(&tex, &linear_mip, &x16, &y16, &z16, &lod, 0xF);
        assert_batch_close(&out, &want, tol, "1x1 mip lod matches scalar");
        // Negative control: without cached borders the 1x1 level still falls back cleanly.
        let mut plain = tex.clone();
        plain.clear_cube_borders();
        let mut out = [Lane16::zero(); 4];
        assert!(
            !cube_face16_implicit(&plain, &base3, &x16, &y16, &z16, None, 0xF, &mut out),
            "unbordered 1x1 implicit must fall back"
        );
        assert_zero_out(&out, "unbordered 1x1 implicit leaves out clean");
        let mut out = [Lane16::zero(); 4];
        assert!(
            !cube_face16_lod(
                &plain,
                &linear_mip,
                &x16,
                &y16,
                &z16,
                Some(&lod),
                0xF,
                &mut out
            ),
            "unbordered 1x1 mip lod must fall back"
        );
        assert_zero_out(&out, "unbordered 1x1 mip lod leaves out clean");
    }

    #[test]
    fn cube_nearest_ignores_wraps_and_takes_fast_path() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 2)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 2)),
        ];
        for (kind, tex) in &textures {
            for wrap in [WrapMode::Repeat, WrapMode::MirroredRepeat] {
                let state = SamplerState {
                    min_filter: FilterMode::Nearest,
                    mag_filter: FilterMode::Nearest,
                    mip_filter: MipFilterMode::None,
                    wrap_s: wrap,
                    wrap_t: wrap,
                    ..SamplerState::default()
                };
                let quads = [
                    face_quad_dirs(0, [-0.25, 0.25, -0.25, 0.25], [-1.0; 4]),
                    face_quad_dirs(0, [-0.25, 0.25, -0.25, 0.25], [-0.75; 4]),
                    face_quad_dirs(0, [-0.25, 0.25, -0.25, 0.25], [0.0; 4]),
                    face_quad_dirs(0, [-0.25, 0.25, -0.25, 0.25], [0.75; 4]),
                ];
                let (x16, y16, z16) = batch_lanes(&quads);
                let active = Lane16::all_ones();
                let mut out = [Lane16::zero(); 4];
                assert!(
                    cube_face16_implicit(tex, &state, &x16, &y16, &z16, None, 0xF, &mut out),
                    "{kind:?} {wrap:?} nearest implicit fast path"
                );
                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, tex, state));
                bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
                let want = per_quad_implicit(tex, &state, &x16, &y16, &z16, 0xF);
                assert_batch_close(
                    &out,
                    &want,
                    0.0,
                    &format!("{kind:?} {wrap:?} nearest clamps"),
                );
                for q in 0..4 {
                    let (xq, yq, zq) = (x16.0[q], y16.0[q], z16.0[q]);
                    let scalar = tex.sample_cube_lod(&state, xq, yq, zq, Lane4::splat_f32(0.0));
                    for c in 0..4 {
                        assert_eq!(
                            out[c].0[q].to_bits(),
                            scalar[c].to_bits(),
                            "{kind:?} {wrap:?} q{q} c{c} matches sample_cube_lod"
                        );
                    }
                }
                let lod = Lane16::splat_f32(0.0);
                let mut out = [Lane16::zero(); 4];
                assert!(
                    cube_face16_lod(tex, &state, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
                    "{kind:?} {wrap:?} nearest explicit fast path"
                );
                bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut out);
                let want = per_quad_lod(tex, &state, &x16, &y16, &z16, &lod, 0xF);
                assert_batch_close(&out, &want, 0.0, &format!("{kind:?} {wrap:?} nearest lod"));
            }
        }
    }

    fn pack_rgb565_levels(tex: &mut Texture) {
        for face in &mut tex.faces {
            for level in face {
                let data = {
                    let TexelData::U8(u8s) = &level.data else {
                        continue;
                    };
                    TexelData::Rgb565(
                        u8s.chunks_exact(4)
                            .map(|px| pack565(px[0], px[1], px[2]))
                            .collect(),
                    )
                };
                level.data = data;
            }
        }
        tex.rebuild_cube_borders();
    }

    fn packed_trilinear_cube() -> Texture {
        let size = 512u32;
        let mut tex = Texture::new(TextureTarget::CubeMap);
        for face in 0..6usize {
            for level in 0..2usize {
                let edge = size >> level;
                let mut bytes = Vec::with_capacity((edge * edge * 4) as usize);
                for y in 0..edge {
                    for x in 0..edge {
                        let r = (x * 7 + y * 3 + face as u32 * 29) as u8;
                        let g = (y * 5 + x * 2 + level as u32 * 17) as u8;
                        let b = (x + y * 2 + face as u32 * 11) as u8;
                        bytes.extend_from_slice(&[r, g, b, 255]);
                    }
                }
                tex.upload_2d(
                    face,
                    level,
                    edge,
                    edge,
                    TexFormat::Rgba8,
                    TexDataType::UnsignedByte,
                    Some(&bytes),
                    UnpackParams::default(),
                )
                .expect("mixed cube upload");
            }
        }
        tex.pack_rgb565_diffuse();
        for face in &tex.faces {
            assert!(
                matches!(face[0].data, TexelData::Rgb565(_)),
                "level 0 packs to Rgb565"
            );
            assert!(matches!(face[1].data, TexelData::U8(_)), "level 1 stays U8");
        }
        tex
    }

    #[test]
    fn packed_single_level_cube_batches_take_fast_path_and_match_per_quad() {
        for kind in [FormatKind::Rgb565, FormatKind::Rgb8] {
            let tex = make_cube(kind, 8, 1);
            for filter in [FilterMode::Linear, FilterMode::Nearest] {
                let state = SamplerState {
                    min_filter: filter,
                    mag_filter: filter,
                    mip_filter: MipFilterMode::None,
                    wrap_s: WrapMode::Repeat,
                    wrap_t: WrapMode::MirroredRepeat,
                    ..SamplerState::default()
                };
                for face in 0..6usize {
                    let quads = if filter == FilterMode::Linear {
                        interior_quads(face)
                    } else {
                        same_face_quads(face)
                    };
                    let (x16, y16, z16) = batch_lanes(&quads);
                    let tol = batch_tolerance(kind, &state);
                    let mut fast = [Lane16::zero(); 4];
                    assert!(
                        cube_face16_implicit(&tex, &state, &x16, &y16, &z16, None, 0xF, &mut fast),
                        "{kind:?} {filter:?} implicit fast path face {face}"
                    );
                    let want = per_quad_implicit(&tex, &state, &x16, &y16, &z16, 0xF);
                    assert_batch_close(
                        &fast,
                        &want,
                        tol,
                        &format!("{kind:?} {filter:?} implicit face {face}"),
                    );
                    let lod = Lane16::splat_f32(0.0);
                    let mut fast_lod = [Lane16::zero(); 4];
                    assert!(
                        cube_face16_lod(
                            &tex,
                            &state,
                            &x16,
                            &y16,
                            &z16,
                            Some(&lod),
                            0xF,
                            &mut fast_lod
                        ),
                        "{kind:?} {filter:?} explicit lod fast path face {face}"
                    );
                    let want_lod = per_quad_lod(&tex, &state, &x16, &y16, &z16, &lod, 0xF);
                    assert_batch_close(
                        &fast_lod,
                        &want_lod,
                        tol,
                        &format!("{kind:?} {filter:?} explicit lod face {face}"),
                    );
                }
            }
        }
    }

    #[test]
    fn mixed_rgb565_u8_trilinear_cube_batches_take_fast_path_and_match_per_quad() {
        let tex = packed_trilinear_cube();
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let d = core::f32::consts::SQRT_2 / 512.0;
        let quad = face_quad_dirs(0, [d, d, -d, -d], [-d, d, -d, d]);
        let (x16, y16, z16) = batch_lanes(&[quad; 4]);
        let lod = cube_implicit_lod_quad(&state, 512, 512, x16.0[0], y16.0[0], z16.0[0]);
        assert!(
            lod.to_f32s().iter().all(|&v| v > 0.0 && v < 1.0),
            "implicit mixed batch must blend levels 0 and 1: {:?}",
            lod.to_f32s()
        );
        let mut fast = [Lane16::zero(); 4];
        assert!(
            cube_face16_implicit(&tex, &state, &x16, &y16, &z16, None, 0xF, &mut fast),
            "mixed Rgb565+U8 implicit fast path"
        );
        let want = per_quad_implicit(&tex, &state, &x16, &y16, &z16, 0xF);
        assert_batch_close(&fast, &want, 1.0 / 255.0, "mixed Rgb565+U8 implicit");
        let lod16 = Lane16([
            Lane4::splat_f32(0.125),
            Lane4::splat_f32(0.375),
            Lane4::splat_f32(0.625),
            Lane4::splat_f32(0.875),
        ]);
        let mut fast_lod = [Lane16::zero(); 4];
        assert!(
            cube_face16_lod(
                &tex,
                &state,
                &x16,
                &y16,
                &z16,
                Some(&lod16),
                0xF,
                &mut fast_lod
            ),
            "mixed Rgb565+U8 explicit lod fast path"
        );
        let want_lod = per_quad_lod(&tex, &state, &x16, &y16, &z16, &lod16, 0xF);
        assert_batch_close(
            &fast_lod,
            &want_lod,
            1.0 / 255.0,
            "mixed Rgb565+U8 explicit lod",
        );
    }

    #[test]
    fn y_flipped_rgb565_linear_matches_scalar_and_nearest_falls_back() {
        let mut tex = make_cube(FormatKind::Rgb565, 8, 2);
        flip_level(&mut tex.faces[0][0]);
        let quads = interior_quads(0);
        let (x16, y16, z16) = batch_lanes(&quads);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let mut fast = [Lane16::zero(); 4];
        assert!(
            cube_face16_implicit(&tex, &linear, &x16, &y16, &z16, None, 0xF, &mut fast),
            "y_flipped Rgb565 linear level must take the fast path"
        );
        let want = per_quad_implicit(&tex, &linear, &x16, &y16, &z16, 0xF);
        assert_batch_close(&fast, &want, 1.0 / 255.0, "y_flipped Rgb565 linear");
        let nearest = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            ..linear
        };
        let mut out = [Lane16::zero(); 4];
        assert!(
            !cube_face16_implicit(&tex, &nearest, &x16, &y16, &z16, None, 0xF, &mut out),
            "y_flipped Rgb565 nearest level must fall back"
        );
        assert_zero_out(&out, "rejected y_flipped nearest leaves out clean");
        let lod = Lane16::splat_f32(0.0);
        let mut out = [Lane16::zero(); 4];
        assert!(
            !cube_face16_lod(&tex, &nearest, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
            "y_flipped Rgb565 nearest explicit lod must fall back"
        );
        assert_zero_out(&out, "rejected y_flipped nearest lod leaves out clean");
    }

    #[test]
    fn rgb565_face_seam_linear_taps_take_bordered_fast_path() {
        let mut tex = colored_cube_levels(8, 4);
        pack_rgb565_levels(&mut tex);
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..SamplerState::default()
        };
        let active = Lane16::all_ones();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, linear));
        let mut plain = tex.clone();
        plain.clear_cube_borders();
        let y = [-0.25, 0.25, -0.25, 0.25];
        let quads = [
            ([1.0; 4], y, [1.0; 4]),
            ([1.0; 4], y, [-1.0; 4]),
            ([1.0; 4], [1.0; 4], [1.0; 4]),
        ];
        // Corner averages expand, average, re-pack to 565 (shifting 170 to 173), and bilinear
        // blend that corner with the three exact face taps.
        let corner = 0.25 * from_u8(173) + 0.5;
        let expected = [
            [1.0f32, 0.0, 0.5, 1.0],
            [0.5, 0.5, 0.5, 1.0],
            [corner, 0.0, corner, 1.0],
        ];
        for (quad, want_color) in quads.into_iter().zip(expected) {
            let (x16, y16, z16) = batch_lanes(&[quad; 4]);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_implicit(&tex, &linear, &x16, &y16, &z16, None, 0xF, &mut out),
                "bordered Rgb565 seam implicit takes the fast path"
            );
            bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut out);
            let want = per_quad_implicit(&tex, &linear, &x16, &y16, &z16, 0xF);
            assert_batch_close(&out, &want, 0.0, "Rgb565 seam implicit matches scalar");
            for ch in 0..4 {
                assert!(
                    (out[ch].0[0].to_f32s()[0] - want_color[ch]).abs() < 1e-4,
                    "{quad:?} ch{ch}: {:?} vs {want_color:?}",
                    out[ch].0[0].to_f32s()
                );
            }
            let lod = Lane16::splat_f32(0.0);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_lod(&tex, &linear, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
                "bordered Rgb565 seam explicit lod takes the fast path"
            );
            bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod, &active, &mut out);
            let want = per_quad_lod(&tex, &linear, &x16, &y16, &z16, &lod, 0xF);
            assert_batch_close(&out, &want, 0.0, "Rgb565 seam explicit lod matches scalar");
            for ch in 0..4 {
                assert!(
                    (out[ch].0[0].to_f32s()[0] - want_color[ch]).abs() < 1e-4,
                    "lod {quad:?} ch{ch}: {:?} vs {want_color:?}",
                    out[ch].0[0].to_f32s()
                );
            }
            // Negative control: without cached borders the Rgb565 seam still falls back.
            let mut plain_out = [Lane16::zero(); 4];
            assert!(
                !cube_face16_implicit(&plain, &linear, &x16, &y16, &z16, None, 0xF, &mut plain_out),
                "unbordered Rgb565 seam implicit must fall back"
            );
            assert_zero_out(
                &plain_out,
                "unbordered Rgb565 seam implicit leaves out clean",
            );
            let mut plain_lod = [Lane16::zero(); 4];
            assert!(
                !cube_face16_lod(
                    &plain,
                    &linear,
                    &x16,
                    &y16,
                    &z16,
                    Some(&lod),
                    0xF,
                    &mut plain_lod
                ),
                "unbordered Rgb565 seam explicit lod must fall back"
            );
            assert_zero_out(&plain_lod, "unbordered Rgb565 seam lod leaves out clean");
        }
    }
}
