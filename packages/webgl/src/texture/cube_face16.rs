// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-lane cube-map batches: project active quads once, then run the 4-quad POT or F32 kernels.

use super::*;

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

/// Projects every active quad with `cube_project_uniform`, writing its face-local `s`/`t`
/// lanes into `s16`/`t16`. Returns one quad mask per cube face; a quad that fails the
/// projection or leaves the fast coordinate range stays out of every mask and needs the
/// per-quad fallback.
#[inline(never)]
fn project_face_groups(
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    qm: u8,
    s16: &mut Lane16,
    t16: &mut Lane16,
) -> [u8; 8] {
    let limit = Lane4::splat_f32(CUBE_FAST_COORD_LIMIT);
    let mut faces = [0u8; 8];
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let Some((face_lane, s, t)) = cube_project_uniform(x.0[q], y.0[q], z.0[q]) else {
            continue;
        };
        if !s.abs().lt(limit).mask_all() || !t.abs().lt(limit).mask_all() {
            continue;
        }
        let f = cube_face_index(face_lane) & 7;
        s16.0[q] = s;
        t16.0[q] = t;
        faces[f] |= 1 << q;
    }
    faces
}

/// Dispatches one POT RGBA8 cube level to the 4-quad linear or nearest kernel, flipping
/// `t` for a top-down level exactly as `cube_pot_level_quad_into` does.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_pot_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some((pixels, w, h)) = cube_pot_level(level) else {
        return false;
    };
    let (Some(ws), Some(wt)) = (fast_wrap(w, state.wrap_s), fast_wrap(h, state.wrap_t)) else {
        return false;
    };
    let flipped;
    let t = if level.y_flipped() {
        flipped = Lane16::splat_f32(1.0).sub(*t);
        &flipped
    } else {
        t
    };
    match filter {
        FilterMode::Linear => {
            sample_u8_linear_pot_4quads(pixels, w, h, ws, wt, s, t, qm, out);
        }
        FilterMode::Nearest => {
            sample_u8_nearest_pot_4quads(pixels, w, h, ws, wt, s, t, qm, out);
        }
    }
    true
}

/// Samples one POT RGBA8 or F32 cube face level for every active quad.
/// `allow_flipped_f32` is false on the implicit-LOD path, whose per-quad reference reads
/// scalar `sample_level` without the F32 kernel's `y_flipped` flip.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_single_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    allow_flipped_f32: bool,
    out: &mut [Lane16; 4],
) -> bool {
    if sample_cube_pot_level_4quads(level, state, filter, s, t, qm, out) {
        return true;
    }
    if matches!(&level.data, TexelData::F32(_))
        && !level.is_srgb()
        && (allow_flipped_f32 || !level.y_flipped())
    {
        return sample_f32_level_4quads(level, state, filter, s, t, qm, out);
    }
    false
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

/// Active quads whose trilinear fraction is not all zero.
#[inline(always)]
fn nonzero_frac_mask(frac: &[Lane4; 4], qm: u8) -> u8 {
    let zero = Lane4::zero();
    let mut mask = 0u8;
    for (q, f) in frac.iter().enumerate() {
        if qm & (1 << q) != 0 && !f.eq(zero).mask_all() {
            mask |= 1 << q;
        }
    }
    mask
}

/// Samples `lo` and `hi` for every active quad in two 4-quad calls and blends with the
/// per-quad `frac`; false when a level needs the per-quad fallback. Quads with a zero
/// fraction skip the high level and keep their low sample, matching the per-quad kernels
/// bit for bit on finite texels.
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
    allow_flipped_f32: bool,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(low) = window.get(lo) else {
        return false;
    };
    let Some(high) = window.get(hi) else {
        return false;
    };
    if sample_cube_pot_level_4quads(low, state, filter, s, t, qm, out) {
        let hi_qm = nonzero_frac_mask(frac, qm);
        if hi_qm == 0 {
            return cube_pot_level(high).is_some();
        }
        let mut high_out = [Lane16::zero(); 4];
        if !sample_cube_pot_level_4quads(high, state, filter, s, t, hi_qm, &mut high_out) {
            return false;
        }
        blend_cube_quads(out, &high_out, hi_qm, frac);
        return true;
    }
    if matches!(&low.data, TexelData::F32(_))
        && !low.is_srgb()
        && matches!(&high.data, TexelData::F32(_))
        && !high.is_srgb()
        && (allow_flipped_f32 || (!low.y_flipped() && !high.y_flipped()))
    {
        if !sample_f32_level_4quads(low, state, filter, s, t, qm, out) {
            return false;
        }
        let hi_qm = nonzero_frac_mask(frac, qm);
        if hi_qm == 0 {
            return true;
        }
        let mut high_out = [Lane16::zero(); 4];
        if !sample_f32_level_4quads(high, state, filter, s, t, hi_qm, &mut high_out) {
            return false;
        }
        blend_cube_quads(out, &high_out, hi_qm, frac);
        return true;
    }
    false
}

/// Mipmapped implicit-LOD cube batch for one face group: computes each active quad's
/// `(lo, hi, frac)` from its face-local `s`/`t`, then samples each distinct `(lo, hi)`
/// group with the 4-quad kernels.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit_mip(
    window: &[MipLevel],
    state: &SamplerState,
    s: &Lane16,
    t: &Lane16,
    w: u32,
    h: u32,
    filter: FilterMode,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = window.len().saturating_sub(1);
    let mut frac = [Lane4::zero(); 4];
    let mut plan = [(0usize, 0usize); 4];
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let lod = state.implicit_lod(s.0[q], t.0[q], w, h);
        let (lo, hi, f) = mip_levels(lod, state.mip_filter, max);
        plan[q] = (lo, hi);
        frac[q] = Lane4::splat_f32(f);
    }
    let mut remaining = qm & 0x0F;
    while remaining != 0 {
        let first = remaining.trailing_zeros() as usize;
        let key = plan[first];
        let mut group = 0u8;
        for (q, &quad_plan) in plan.iter().enumerate() {
            if remaining & (1 << q) != 0 && quad_plan == key {
                group |= 1 << q;
            }
        }
        remaining &= !group;
        let (lo, hi) = key;
        let ok = if lo == hi {
            match window.get(lo) {
                Some(level) => {
                    sample_cube_single_level_4quads(level, state, filter, s, t, group, false, out)
                }
                None => false,
            }
        } else {
            sample_cube_two_levels_4quads(
                window, state, filter, lo, hi, s, t, &frac, group, false, out,
            )
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Implicit-LOD cube sampling for one face group: single-level kernels when the window
/// has one reachable level, otherwise the grouped `(lo, hi)` mip sampler.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_implicit_face(
    tex: &Texture,
    state: &SamplerState,
    face: usize,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let Some((window, (w, h))) = tex.level_window(face, state) else {
        return false;
    };
    if w == 0 || h == 0 {
        return false;
    }
    let filter = state.min_filter;
    let Some(first) = window.first() else {
        return false;
    };
    if state.mip_filter == MipFilterMode::None || window.len() <= 1 {
        return sample_cube_single_level_4quads(first, state, filter, s, t, qm, false, out);
    }
    if qm > 0x0F {
        // Defensive second call site keeps wasm-opt from inlining the mip body.
        let _ = cube_face16_implicit_mip(window, state, s, t, w, h, filter, qm, out);
    }
    cube_face16_implicit_mip(window, state, s, t, w, h, filter, qm, out)
}

/// Mixed-face implicit-LOD batch: groups uniform-projected quads by face and retries only
/// the remaining quads per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit_multi(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let mut s16 = Lane16::zero();
    let mut t16 = Lane16::zero();
    let faces = project_face_groups(x, y, z, qm, &mut s16, &mut t16);
    let mut done = 0u8;
    let mut retry = 0u8;
    for (face, &face_qm) in faces.iter().enumerate().take(6) {
        if face_qm == 0 {
            continue;
        }
        done |= face_qm;
        if !sample_cube_implicit_face(tex, state, face, &s16, &t16, face_qm, out) {
            retry |= face_qm;
        }
    }
    retry |= qm & !done;
    for q in 0..4 {
        if retry & (1 << q) != 0 {
            tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
        }
    }
    true
}

/// Implicit-LOD cube batch: one shared face takes the single-face path; mixed-face batches
/// group uniform-projected quads by face and retry only the remaining quads per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_implicit(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: Option<&Lane16>,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let _ = lod;
    if qm == 0 {
        return true;
    }
    if state.min_filter != state.mag_filter {
        return false;
    }
    let mut s16 = Lane16::zero();
    let mut t16 = Lane16::zero();
    if let Some(face) = project_shared_face(x, y, z, qm, &mut s16, &mut t16) {
        return sample_cube_implicit_face(tex, state, face, &s16, &t16, qm, out);
    }
    if qm > 0x0F {
        // Defensive second call site keeps wasm-opt from inlining the multi-face body.
        let _ = cube_face16_implicit_multi(tex, state, x, y, z, qm, out);
    }
    cube_face16_implicit_multi(tex, state, x, y, z, qm, out)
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
    if mag.mask_any() && !mag_all {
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

/// Explicit-LOD cube sampling for one face group: plans the shared `(filter, lo, hi)` and
/// runs the 4-quad kernels; false when quads disagree on the plan or a level needs the
/// per-quad fallback.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_cube_lod_face(
    window: &[MipLevel],
    state: &SamplerState,
    lod: &Lane16,
    s: &Lane16,
    t: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = window.len().saturating_sub(1);
    let mut frac = [Lane4::zero(); 4];
    let first = (qm.trailing_zeros() as usize) & 3;
    let lod0 = lod.0[first];
    let uniform_lod = (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].eq(lod0).mask_all());
    let mut packed = u32::MAX;
    if uniform_lod {
        let plan = cube_lod_plan(&lod0, state, max, &mut frac[first]);
        if plan == u32::MAX {
            return false;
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
            let plan = cube_lod_plan(&lod.0[q], state, max, slot);
            if plan == u32::MAX {
                return false;
            }
            if packed == u32::MAX {
                packed = plan;
            } else if packed != plan {
                return false;
            }
        }
    }
    if packed == u32::MAX {
        return true;
    }
    let filter = if packed & (1 << 16) != 0 {
        state.mag_filter
    } else {
        state.min_filter
    };
    let lo = (packed & 0xff) as usize;
    let hi = ((packed >> 8) & 0xff) as usize;
    if lo == hi {
        let Some(level) = window.get(lo) else {
            return false;
        };
        return sample_cube_single_level_4quads(level, state, filter, s, t, qm, true, out);
    }
    sample_cube_two_levels_4quads(window, state, filter, lo, hi, s, t, &frac, qm, true, out)
}

/// Mixed-face explicit-LOD batch: groups uniform-projected quads by face and retries only
/// the remaining quads per quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn cube_face16_lod_multi(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let mut s16 = Lane16::zero();
    let mut t16 = Lane16::zero();
    let faces = project_face_groups(x, y, z, qm, &mut s16, &mut t16);
    let mut done = 0u8;
    let mut retry = 0u8;
    for (face, &face_qm) in faces.iter().enumerate().take(6) {
        if face_qm == 0 {
            continue;
        }
        done |= face_qm;
        let ok = match tex.level_window(face, state) {
            Some((window, _)) => sample_cube_lod_face(window, state, lod, &s16, &t16, face_qm, out),
            None => false,
        };
        if !ok {
            retry |= face_qm;
        }
    }
    retry |= qm & !done;
    for q in 0..4 {
        if retry & (1 << q) != 0 {
            tex.sample_cube_lod_quad_into(state, x, y, z, lod, out, q);
        }
    }
    true
}

/// Explicit-LOD cube batch: one shared face takes the single-face path; mixed-face batches
/// group uniform-projected quads by face and retry only the remaining quads per quad.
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
    if let Some(face) = project_shared_face(x, y, z, qm, &mut s16, &mut t16) {
        let Some((window, _)) = tex.level_window(face, state) else {
            return false;
        };
        return sample_cube_lod_face(window, state, lod, &s16, &t16, qm, out);
    }
    if qm > 0x0F {
        // Defensive second call site keeps wasm-opt from inlining the multi-face body.
        let _ = cube_face16_lod_multi(tex, state, x, y, z, lod, qm, out);
    }
    cube_face16_lod_multi(tex, state, x, y, z, lod, qm, out)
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
                }
                w = (w / 2).max(1);
                h = (h / 2).max(1);
            }
        }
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

    fn face_pattern_quads(faces: [usize; 4]) -> [QuadDirs; 4] {
        core::array::from_fn(|q| same_face_quads(faces[q])[q])
    }

    fn seam_quad() -> QuadDirs {
        (
            [1.0, 0.5, 1.0, 0.25],
            [0.5, 1.0, 0.25, 1.0],
            [0.25, 0.25, 0.5, 0.5],
        )
    }

    fn face_patterns() -> Vec<[usize; 4]> {
        vec![
            [0, 0, 1, 1],
            [2, 2, 3, 3],
            [4, 4, 5, 5],
            [0, 0, 2, 2],
            [1, 1, 4, 4],
            [3, 3, 5, 5],
            [0, 0, 0, 1],
            [2, 2, 2, 3],
            [4, 4, 4, 5],
            [0, 1, 2, 3],
            [1, 2, 3, 4],
            [2, 3, 4, 5],
            [3, 4, 5, 0],
            [4, 5, 0, 1],
            [5, 0, 1, 2],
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

    fn assert_bits_eq(got: &[Lane16; 4], want: &[Lane16; 4], ctx: &str) {
        for c in 0..4 {
            for q in 0..4 {
                assert_eq!(
                    got[c].0[q].to_bits(),
                    want[c].0[q].to_bits(),
                    "{ctx} c{c} q{q}"
                );
            }
        }
    }

    fn flip_level(level: &mut MipLevel) {
        let w = level.width as usize;
        let h = level.height as usize;
        let row = w * 4;
        match &mut level.data {
            TexelData::U8(data) => {
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            TexelData::F32(data) => {
                let data = Rc::make_mut(data);
                for r in 0..h / 2 {
                    let (lo, hi) = data.split_at_mut((h - 1 - r) * row);
                    lo[r * row..(r + 1) * row].swap_with_slice(&mut hi[..row]);
                }
            }
            _ => panic!("flip_level needs U8 or F32 storage"),
        }
        level.set_y_flipped(true);
    }

    #[test]
    fn implicit_cube_batches_match_per_quad_bit_exact() {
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
                                assert_bits_eq(
                                    &got,
                                    &want,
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
    fn explicit_lod_cube_batches_match_per_quad_bit_exact() {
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
                                assert_bits_eq(
                                    &got,
                                    &want,
                                    &format!("cubelod {kind:?} {state:?} f{face} l{li} m{mask:#x}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cube_batch_fast_paths_are_taken_for_uniform_batches() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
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
            let quads = same_face_quads(0);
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
            let repeated = [quads[0]; 4];
            let (ux, uy, uz) = batch_lanes(&repeated);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_implicit(tex, &linear, &ux, &uy, &uz, None, 0xF, &mut out),
                "{kind:?} mipmapped implicit batch must take the fast path"
            );
            let lod = Lane16::splat_f32(1.0);
            let mut out = [Lane16::zero(); 4];
            assert!(
                cube_face16_lod(tex, &linear, &x16, &y16, &z16, Some(&lod), 0xF, &mut out),
                "{kind:?} explicit-LOD batch must take the fast path"
            );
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
        assert_bits_eq(
            &out,
            &per_quad_implicit(&tex, &state, &mx, &my, &mz, 0xF),
            "mixed faces implicit",
        );
        assert!(cube_face16_implicit(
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
        assert_bits_eq(
            &out,
            &per_quad_implicit(&tex, &state, &sx, &sy, &sz, 0xF),
            "straddling implicit",
        );
        assert!(cube_face16_implicit(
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
        assert_bits_eq(
            &out,
            &per_quad_implicit(&tex, &state, &dx, &dy, &dz, 0xF),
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
        assert_bits_eq(
            &out,
            &per_quad_lod(&tex, &state, &qx, &qy, &qz, &mixed_lod, 0xF),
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
        assert_bits_eq(
            &out,
            &per_quad_implicit(&tex, &state, &gx, &gy, &gz, 0x1),
            "inactive garbage",
        );

        // A partially active lane samples its whole quad and leaves the rest zeroed.
        let mut act = [Lane4::zero(); 4];
        act[2] = Lane4::from_f32s(1.0, 0.0, 0.0, 0.0).ne(Lane4::zero());
        let partial = Lane16(act);
        let mut out = [Lane16::zero(); 4];
        bound.sample_cube_16(0, &qx, &qy, &qz, &partial, &mut out);
        assert_bits_eq(
            &out,
            &per_quad_implicit(&tex, &state, &qx, &qy, &qz, 0x4),
            "partial lane",
        );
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
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            for face in 0..6 {
                let quads = [same_face_quads(face)[0]; 4];
                let (x, y, z) = batch_lanes(&quads);
                let active = Lane16::all_ones();
                let mut got = [Lane16::zero(); 4];
                bound.sample_cube_16(0, &x, &y, &z, &active, &mut got);
                let want = per_quad_implicit(&tex, &state, &x, &y, &z, 0xF);
                assert_bits_eq(
                    &got,
                    &want,
                    &format!("flipped implicit {kind:?} face {face}"),
                );
                let lod = Lane16::splat_f32(1.5);
                let mut got = [Lane16::zero(); 4];
                bound.sample_cube_lod_16(0, &x, &y, &z, &lod, &active, &mut got);
                let want = per_quad_lod(&tex, &state, &x, &y, &z, &lod, 0xF);
                assert_bits_eq(&got, &want, &format!("flipped lod {kind:?} face {face}"));
            }
        }
    }

    fn active_face_count(faces: [usize; 4], mask: u8) -> usize {
        let mut seen = [false; 6];
        for q in 0..4 {
            if mask & (1 << q) != 0 {
                seen[faces[q]] = true;
            }
        }
        seen.iter().filter(|&&seen| seen).count()
    }

    #[test]
    fn multi_face_cube_lod_batches_match_per_quad_bit_exact() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 8, 4)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
        ];
        let states = [
            (FilterMode::Nearest, MipFilterMode::Nearest),
            (FilterMode::Linear, MipFilterMode::None),
            (FilterMode::Linear, MipFilterMode::Nearest),
            (FilterMode::Linear, MipFilterMode::Linear),
        ];
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.5),
            Lane16([
                Lane4::splat_f32(0.2),
                Lane4::splat_f32(0.3),
                Lane4::splat_f32(0.4),
                Lane4::splat_f32(0.5),
            ]),
        ];
        let patterns = face_patterns();
        for (kind, tex) in &textures {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                for &(filter, mip_filter) in &states {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, tex, state));
                    for faces in &patterns {
                        let quads = face_pattern_quads(*faces);
                        let (x16, y16, z16) = batch_lanes(&quads);
                        for (li, lod) in lods.iter().enumerate() {
                            for &mask in &[0xFu8, 0x5, 0xA] {
                                let active = active_quads(mask);
                                let mut got = [Lane16::zero(); 4];
                                bound.sample_cube_lod_16(
                                    0, &x16, &y16, &z16, lod, &active, &mut got,
                                );
                                let want = per_quad_lod(tex, &state, &x16, &y16, &z16, lod, mask);
                                let ctx = format!(
                                    "multi lod {kind:?} {state:?} f{faces:?} l{li} m{mask:#x}"
                                );
                                assert_bits_eq(&got, &want, &ctx);
                                if active_face_count(*faces, mask) > 1 {
                                    let mut direct = [Lane16::zero(); 4];
                                    assert!(
                                        cube_face16_lod(
                                            tex,
                                            &state,
                                            &x16,
                                            &y16,
                                            &z16,
                                            Some(lod),
                                            mask,
                                            &mut direct
                                        ),
                                        "multi-face lod must finish in batch: {ctx}"
                                    );
                                    assert_bits_eq(&direct, &want, &ctx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn multi_face_cube_implicit_batches_match_per_quad_bit_exact() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
            (FormatKind::U8, make_cube(FormatKind::U8, 3, 2)),
        ];
        let states = [
            (FilterMode::Linear, MipFilterMode::None),
            (FilterMode::Linear, MipFilterMode::Nearest),
            (FilterMode::Linear, MipFilterMode::Linear),
            (FilterMode::Nearest, MipFilterMode::Linear),
        ];
        let patterns = face_patterns();
        for (kind, tex) in &textures {
            for wrap in [
                WrapMode::Repeat,
                WrapMode::ClampToEdge,
                WrapMode::MirroredRepeat,
            ] {
                for &(filter, mip_filter) in &states {
                    let state = SamplerState {
                        min_filter: filter,
                        mag_filter: filter,
                        mip_filter,
                        wrap_s: wrap,
                        wrap_t: wrap,
                        ..SamplerState::default()
                    };
                    let mut bound = BoundSamplers::new();
                    assert!(bound.bind(0, tex, state));
                    for faces in &patterns {
                        let quads = face_pattern_quads(*faces);
                        let (x16, y16, z16) = batch_lanes(&quads);
                        for &mask in &[0xFu8, 0x5, 0xA] {
                            let active = active_quads(mask);
                            let mut got = [Lane16::zero(); 4];
                            bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut got);
                            let want = per_quad_implicit(tex, &state, &x16, &y16, &z16, mask);
                            let ctx =
                                format!("multi implicit {kind:?} {state:?} f{faces:?} m{mask:#x}");
                            assert_bits_eq(&got, &want, &ctx);
                            if active_face_count(*faces, mask) > 1 {
                                let mut direct = [Lane16::zero(); 4];
                                assert!(
                                    cube_face16_implicit(
                                        tex,
                                        &state,
                                        &x16,
                                        &y16,
                                        &z16,
                                        None,
                                        mask,
                                        &mut direct
                                    ),
                                    "multi-face implicit must finish in batch: {ctx}"
                                );
                                assert_bits_eq(&direct, &want, &ctx);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mixed_seam_cube_batches_match_per_quad_bit_exact() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
        ];
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(1.5),
        ];
        let seam = seam_quad();
        for (kind, tex) in &textures {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            for face in 0..6 {
                let clean = same_face_quads(face);
                for seam_pos in 0..4 {
                    let mut quads = [seam; 4];
                    let mut next_clean = 0;
                    for (q, quad) in quads.iter_mut().enumerate() {
                        if q != seam_pos {
                            *quad = clean[next_clean];
                            next_clean += 1;
                        }
                    }
                    let (x16, y16, z16) = batch_lanes(&quads);
                    let active = Lane16::all_ones();
                    let mut got = [Lane16::zero(); 4];
                    bound.sample_cube_16(0, &x16, &y16, &z16, &active, &mut got);
                    let want = per_quad_implicit(tex, &state, &x16, &y16, &z16, 0xF);
                    let ctx = format!("mixed-seam implicit {kind:?} f{face} p{seam_pos}");
                    assert_bits_eq(&got, &want, &ctx);
                    let mut direct = [Lane16::zero(); 4];
                    assert!(
                        cube_face16_implicit(tex, &state, &x16, &y16, &z16, None, 0xF, &mut direct),
                        "{ctx} must finish in batch"
                    );
                    assert_bits_eq(&direct, &want, &ctx);
                    for (li, lod) in lods.iter().enumerate() {
                        let mut got = [Lane16::zero(); 4];
                        bound.sample_cube_lod_16(0, &x16, &y16, &z16, lod, &active, &mut got);
                        let want = per_quad_lod(tex, &state, &x16, &y16, &z16, lod, 0xF);
                        let ctx = format!("mixed-seam lod {kind:?} f{face} p{seam_pos} l{li}");
                        assert_bits_eq(&got, &want, &ctx);
                        let mut direct = [Lane16::zero(); 4];
                        assert!(
                            cube_face16_lod(
                                tex,
                                &state,
                                &x16,
                                &y16,
                                &z16,
                                Some(lod),
                                0xF,
                                &mut direct
                            ),
                            "{ctx} must finish in batch"
                        );
                        assert_bits_eq(&direct, &want, &ctx);
                    }
                    let clean_mask = 0xFu8 & !(1u8 << seam_pos);
                    let mut s16 = Lane16::zero();
                    let mut t16 = Lane16::zero();
                    let faces = project_face_groups(&x16, &y16, &z16, 0xF, &mut s16, &mut t16);
                    assert_eq!(faces[face], clean_mask, "{ctx} face grouping");
                    let (window, _) = tex.level_window(face, &state).expect("clean face");
                    let lod = Lane16::splat_f32(1.5);
                    let mut tmp = [Lane16::zero(); 4];
                    assert!(
                        sample_cube_lod_face(
                            window, &state, &lod, &s16, &t16, clean_mask, &mut tmp
                        ),
                        "{ctx} clean quads must batch on the face kernel"
                    );
                    let mut tmp = [Lane16::zero(); 4];
                    assert!(
                        sample_cube_implicit_face(
                            tex, &state, face, &s16, &t16, clean_mask, &mut tmp
                        ),
                        "{ctx} clean implicit quads must batch on the face kernel"
                    );
                }
            }
        }
    }

    #[test]
    fn zero_frac_trilinear_skip_and_nonfinite_edges_match_per_quad() {
        let textures = [
            (FormatKind::U8, make_cube(FormatKind::U8, 4, 3)),
            (FormatKind::F32, make_cube(FormatKind::F32, 4, 3)),
        ];
        let state = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let lods = [
            Lane16::splat_f32(0.0),
            Lane16::splat_f32(1.0),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(1.5),
            Lane16::splat_f32(f32::NAN),
            Lane16::splat_f32(f32::INFINITY),
            Lane16::splat_f32(f32::NEG_INFINITY),
        ];
        let patterns = [same_face_quads(0), face_pattern_quads([0, 0, 1, 1])];
        for (kind, tex) in &textures {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, tex, state));
            for (pi, quads) in patterns.iter().enumerate() {
                let (x16, y16, z16) = batch_lanes(quads);
                let active = Lane16::all_ones();
                let mut results = [[Lane16::zero(); 4]; 7];
                for (li, lod) in lods.iter().enumerate() {
                    let mut got = [Lane16::zero(); 4];
                    bound.sample_cube_lod_16(0, &x16, &y16, &z16, lod, &active, &mut got);
                    let want = per_quad_lod(tex, &state, &x16, &y16, &z16, lod, 0xF);
                    assert_bits_eq(&got, &want, &format!("zero-frac {kind:?} p{pi} l{li}"));
                    results[li] = got;
                }
                // Non-zero frac 0.5 blends level 1 over level 0.
                let differs = (0..4).any(|c| {
                    (0..4).any(|q| results[0][c].0[q].to_bits() != results[2][c].0[q].to_bits())
                });
                assert!(
                    differs,
                    "{kind:?} p{pi}: nonzero frac must blend the high level"
                );
                // NaN/Inf LODs select the magnified level-0 sample.
                assert_bits_eq(&results[0], &results[4], &format!("{kind:?} NaN lod"));
                assert_bits_eq(&results[0], &results[5], &format!("{kind:?} +Inf lod"));
                assert_bits_eq(&results[0], &results[6], &format!("{kind:?} -Inf lod"));
            }
        }

        // Non-finite texels in the high level: a zero frac skips it, a non-zero frac blends it.
        let mut ftex = make_cube(FormatKind::F32, 4, 3);
        let TexelData::F32(data) = &mut ftex.faces[0][2].data else {
            panic!("f32 level expected");
        };
        for (i, value) in Rc::make_mut(data).iter_mut().enumerate() {
            match i % 4 {
                0 => *value = f32::INFINITY,
                1 => *value = f32::NAN,
                _ => {}
            }
        }
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &ftex, state));
        let quads = same_face_quads(0);
        let (x16, y16, z16) = batch_lanes(&quads);
        let active = Lane16::all_ones();
        let lod_zero = Lane16::splat_f32(1.0);
        let mut skipped = [Lane16::zero(); 4];
        bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod_zero, &active, &mut skipped);
        let finite =
            (0..4).all(|c| (0..4).all(|q| skipped[c].0[q].to_f32s().iter().all(|v| v.is_finite())));
        assert!(finite, "zero frac must skip the non-finite high level");
        let lod_half = Lane16::splat_f32(1.5);
        let mut got = [Lane16::zero(); 4];
        bound.sample_cube_lod_16(0, &x16, &y16, &z16, &lod_half, &active, &mut got);
        let want = per_quad_lod(&ftex, &state, &x16, &y16, &z16, &lod_half, 0xF);
        for c in 0..4 {
            for q in 0..4 {
                let g = got[c].0[q].to_f32s();
                let w = want[c].0[q].to_f32s();
                for lane in 0..4 {
                    assert!(
                        g[lane].to_bits() == w[lane].to_bits()
                            || (g[lane].is_nan() && w[lane].is_nan()),
                        "non-finite high c{c} q{q} l{lane}: {} vs {}",
                        g[lane],
                        w[lane]
                    );
                }
            }
        }
        let has_nonfinite =
            (0..4).any(|c| (0..4).any(|q| got[c].0[q].to_f32s().iter().any(|v| !v.is_finite())));
        assert!(
            has_nonfinite,
            "non-finite high level must propagate with non-zero frac"
        );
    }
}
