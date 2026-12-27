// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Fills the unbound or empty-texture default: `(0, 0, 0, 1)` on active quads, zero elsewhere.
#[cold]
#[inline(never)]
pub(super) fn fill_missing(active: &Lane16, out: &mut [Lane16; 4]) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    for q in 0..4 {
        let alpha = if active.0[q].mask_any() { one } else { zero };
        out[0].0[q] = zero;
        out[1].0[q] = zero;
        out[2].0[q] = zero;
        out[3].0[q] = alpha;
    }
}

/// Packs the four quads' active bits into a mask, so the hot paths test it once.
#[inline(always)]
pub(super) fn active_mask(active: &Lane16) -> u8 {
    active.quad_mask()
}

/// Zeroes the quads a mask marks inactive, keeping the batch contract without clearing
/// all 256 bytes of `out` on the all-active hot path. Outlined so the zero vector stays
/// out of the caller's live range across its later calls.
#[inline(never)]
pub(super) fn clear_inactive_mask(qm: u8, out: &mut [Lane16; 4]) {
    if qm == 0xF {
        return;
    }
    let zero = Lane4::zero();
    let mut clear = |q: usize| {
        out[0].0[q] = zero;
        out[1].0[q] = zero;
        out[2].0[q] = zero;
        out[3].0[q] = zero;
    };
    if qm & 1 == 0 {
        clear(0);
    }
    if qm & 2 == 0 {
        clear(1);
    }
    if qm & 4 == 0 {
        clear(2);
    }
    if qm & 8 == 0 {
        clear(3);
    }
}

/// Active-quad mask with a branchless all-active test, clearing inactive quads as needed.
#[inline(always)]
pub(super) fn active_mask_clear(active: &Lane16, out: &mut [Lane16; 4]) -> u8 {
    if active.mask_all() {
        return 0xF;
    }
    let qm = active_mask(active);
    clear_inactive_mask(qm, out);
    qm
}

/// Returns `126 - 2 * lod_bias` when nearest-mip implicit sampling can use the exponent
/// identity instead of `log2`; `None` keeps the general path.
#[inline(always)]
pub(super) fn nearest_mip_exp_offset(state: &SamplerState, max: usize) -> Option<i32> {
    let bias = state.lod_bias;
    if state.mip_filter == MipFilterMode::Nearest
        && state.min_filter == state.mag_filter
        && state.min_lod <= 0.0
        && state.max_lod >= max as f32
        && bias.is_finite()
        && bias == bias.trunc()
        && bias.abs() <= 32.0
    {
        Some(126 - 2 * (bias as i32))
    } else {
        None
    }
}

/// Exact `round_nonneg(0.5 * log2(rho_sq) + bias).min(max)` from the exponent field, where
/// `exp_offset` is `126 - 2 * bias` for an integer `bias`.
#[inline(always)]
pub(super) fn nearest_mip_level_from_rho_sq(rho_sq: f32, exp_offset: i32, max: usize) -> usize {
    let bits = rho_sq.max(f32::MIN_POSITIVE).to_bits();
    ((((bits >> 23) as i32 - exp_offset).max(0) as u32 >> 1).min(max as u32)) as usize
}

/// Four-lane [`nearest_mip_level_from_rho_sq`], matching the scalar helper on every `f32`.
#[inline(always)]
pub(super) fn nearest_mip_levels_lane4(rho_sq: Lane4, exp_offset: i32, max: usize) -> [u8; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // `f32x4.pmax` returns its first operand on NaN; bound first keeps NaN at level 0.
        let clamped = Lane4::splat_f32(f32::MIN_POSITIVE).max(rho_sq);
        let exp = u32x4_shr(clamped.0, 23);
        let shifted = i32x4_max(i32x4_sub(exp, i32x4_splat(exp_offset)), i32x4_splat(0));
        let level = i32x4_min(u32x4_shr(shifted, 1), i32x4_splat(max.min(255) as i32));
        let l = Lane4(level).to_u32s();
        [l[0] as u8, l[1] as u8, l[2] as u8, l[3] as u8]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = rho_sq.to_f32s();
        [
            nearest_mip_level_from_rho_sq(v[0], exp_offset, max) as u8,
            nearest_mip_level_from_rho_sq(v[1], exp_offset, max) as u8,
            nearest_mip_level_from_rho_sq(v[2], exp_offset, max) as u8,
            nearest_mip_level_from_rho_sq(v[3], exp_offset, max) as u8,
        ]
    }
}

/// Writes one quad's RGBA lanes into `out`.
#[inline(always)]
pub(super) fn write_quad_into(out: &mut [Lane16; 4], q: usize, color: [Lane4; 4]) {
    // Every caller passes `0..4`; the mask hands the optimizer the bound, so the four stores
    // stay check-free and no panic path survives into the kernels.
    let q = q & 3;
    out[0].0[q] = color[0];
    out[1].0[q] = color[1];
    out[2].0[q] = color[2];
    out[3].0[q] = color[3];
}

/// Writes `a + (b - a) * f` for each channel of quad `q`, straight into `out`.
/// Kept unfused: the batch and per-quad kernels are asserted bit-identical, and the scalar
/// reference (`lerp4`) rounds the multiply and the add separately.
#[inline(always)]
pub(super) fn write_lerp_into(
    out: &mut [Lane16; 4],
    q: usize,
    a: [Lane4; 4],
    b: [Lane4; 4],
    f: Lane4,
) {
    // Every caller passes `0..4`; the mask hands the optimizer the bound.
    let q = q & 3;
    out[0].0[q] = a[0].add(b[0].sub(a[0]).mul(f));
    out[1].0[q] = a[1].add(b[1].sub(a[1]).mul(f));
    out[2].0[q] = a[2].add(b[2].sub(a[2]).mul(f));
    out[3].0[q] = a[3].add(b[3].sub(a[3]).mul(f));
}

/// Blends quad `q` in place from `a` to its current value with `a + (b - a) * f`.
#[inline(always)]
pub(super) fn write_lerp_into_self(out: &mut [Lane16; 4], q: usize, a: [Lane4; 4], f: Lane4) {
    let q = q & 3;
    out[0].0[q] = a[0].add(out[0].0[q].sub(a[0]).mul(f));
    out[1].0[q] = a[1].add(out[1].0[q].sub(a[1]).mul(f));
    out[2].0[q] = a[2].add(out[2].0[q].sub(a[2]).mul(f));
    out[3].0[q] = a[3].add(out[3].0[q].sub(a[3]).mul(f));
}

/// Reads quad `q` of a 16-wide color back into the 4-wide form the kernels take.
#[inline(always)]
pub(super) fn quad_color(out: &[Lane16; 4], q: usize) -> [Lane4; 4] {
    [out[0].0[q], out[1].0[q], out[2].0[q], out[3].0[q]]
}

/// True when quad `q` shares the uniform `(filter, lo, hi)` plan or is inactive.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn same_level_plan(
    qm: u8,
    q: usize,
    mag_bits: u8,
    lo: u32,
    hi: u32,
    filter: FilterMode,
    low: usize,
    high: usize,
    state: &SamplerState,
) -> bool {
    qm & (1 << (q & 3)) == 0
        || (mip_filter(mag_bits, q, state) == filter
            && packed_level_at(lo, q) == low
            && packed_level_at(hi, q) == high)
}

/// Cold divergent-level arm of [`sample_2d_mip_16`]: groups quads by `(filter, lo, hi)`
/// and samples each group straight into `out`; false hands the batch to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_16_divergent<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let kind = gather_kind::<POT>();
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        // Every active quad that shares this group's level pair and filter, in one mask.
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let Some(low) = levels.get(key.1).and_then(|l| fast_level(kind, l, state)) else {
            return false;
        };
        let high = if key.1 == key.2 {
            None
        } else {
            match levels.get(key.2).and_then(|l| fast_level(kind, l, state)) {
                Some(high) => Some(high),
                None => return false,
            }
        };
        for q in 0..4 {
            if group & (1 << q) == 0 {
                continue;
            }
            let Some(high) = high else {
                fast_level_color_into_at(&low, key.0, u, v, out, q);
                continue;
            };
            // The low level blends into a 4-lane color, the high level lands in `out`, then
            // one lerp: the same `a + (b - a) * f` the 16-wide batch path applies.
            let f = Lane4::splat_f32(lane_f32(frac, q));
            blend_quad_two_levels(&low, &high, key.0, u, v, q, f, out);
        }
    }
    true
}

/// Blends a 16-wide high-level batch over `out` with the per-quad fraction `frac`.
#[inline(always)]
pub(super) fn blend_level_batches_into(
    out: &mut [Lane16; 4],
    high: &[Lane16; 4],
    qm: u8,
    frac: Lane4,
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = Lane4::splat_f32(lane_f32(frac, q));
        for c in 0..4 {
            let a = out[c].0[q];
            let b = high[c].0[q];
            out[c].0[q] = a.add(b.sub(a).mul(f));
        }
    }
}

/// Uniform-level arm of [`sample_2d_mip_16`]; false hands the batch to the slow path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_16_uniform<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    filter: FilterMode,
    low_level: usize,
    high_level: usize,
    frac: Lane4,
    out: &mut [Lane16; 4],
) -> bool {
    let kind = gather_kind::<POT>();
    let Some(low) = levels.get(low_level) else {
        return false;
    };
    if low_level == high_level {
        return sample_fast_level_4quads::<POT>(low, state, filter, u, v, qm, out);
    }
    let Some(high) = levels.get(high_level) else {
        return false;
    };
    let (Some(low), Some(high)) = (fast_level(kind, low, state), fast_level(kind, high, state))
    else {
        return false;
    };
    // Both levels run through the 16-wide kernels, then blend with unfused `a + (b - a) * f`.
    fast_level_quads(&low, filter, u, v, qm, out);
    let mut high_out = [Lane16::zero(); 4];
    fast_level_quads(&high, filter, u, v, qm, &mut high_out);
    blend_level_batches_into(out, &high_out, qm, frac);
    true
}

/// Mipmapped RGBA8 sampling for all four quads, called directly from `sample_2d_16` so
/// neither an indirect call nor the cold path's frame sits on the hot path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_16<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let (w, h) = base;
    if qm == 0 {
        return;
    }
    let max = levels.len().saturating_sub(1);
    // One rho per active quad, so the LOD vector is built once for the whole batch.
    let mag_rho_sq = state.mag_rho_sq();
    let (w_f, h_f) = (Lane4::splat_f32(w as f32), Lane4::splat_f32(h as f32));
    let mut magnified = state.min_lod <= 0.0;
    let (mut r0, mut r1, mut r2, mut r3) = (1.0f32, 1.0f32, 1.0f32, 1.0f32);
    if qm & 1 != 0 {
        let r = quad_rho_sq_scaled(u.0[0], v.0[0], w_f, h_f);
        r0 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 2 != 0 {
        let r = quad_rho_sq_scaled(u.0[1], v.0[1], w_f, h_f);
        r1 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 4 != 0 {
        let r = quad_rho_sq_scaled(u.0[2], v.0[2], w_f, h_f);
        r2 = r;
        magnified &= r <= mag_rho_sq;
    }
    if qm & 8 != 0 {
        let r = quad_rho_sq_scaled(u.0[3], v.0[3], w_f, h_f);
        r3 = r;
        magnified &= r <= mag_rho_sq;
    }
    if magnified {
        let Some(first) = levels.first() else {
            return sample_2d_16_slow(state, levels, u, v, active, out);
        };
        if !sample_fast_level_4quads::<POT>(first, state, state.mag_filter, u, v, qm, out) {
            sample_2d_16_slow(state, levels, u, v, active, out);
        }
        return;
    }
    if let Some(exp_offset) = nearest_mip_exp_offset(state, max) {
        let l0 = if qm & 1 != 0 {
            nearest_mip_level_from_rho_sq(r0, exp_offset, max)
        } else {
            0
        };
        let l1 = if qm & 2 != 0 {
            nearest_mip_level_from_rho_sq(r1, exp_offset, max)
        } else {
            0
        };
        let l2 = if qm & 4 != 0 {
            nearest_mip_level_from_rho_sq(r2, exp_offset, max)
        } else {
            0
        };
        let l3 = if qm & 8 != 0 {
            nearest_mip_level_from_rho_sq(r3, exp_offset, max)
        } else {
            0
        };
        let ls = [l0, l1, l2, l3];
        let first = (qm.trailing_zeros() as usize) & 3;
        let lvl0 = ls[first];
        let uniform = (0..4).all(|q| qm & (1 << q) == 0 || ls[q] == lvl0);
        if uniform {
            let Some(level) = levels.get(lvl0) else {
                sample_2d_16_slow(state, levels, u, v, active, out);
                return;
            };
            if !sample_fast_level_4quads::<POT>(level, state, state.min_filter, u, v, qm, out) {
                sample_2d_16_slow(state, levels, u, v, active, out);
            }
            return;
        }
        let lo = (ls[0] as u32)
            | ((ls[1] as u32) << 8)
            | ((ls[2] as u32) << 16)
            | ((ls[3] as u32) << 24);
        if !sample_2d_mip_16_divergent::<POT>(
            levels,
            state,
            u,
            v,
            qm,
            lo,
            lo,
            0,
            Lane4::zero(),
            out,
        ) {
            sample_2d_16_slow(state, levels, u, v, active, out);
        }
        return;
    }
    let lod = quad_log2(Lane4::from_f32s(r0, r1, r2, r3))
        .mul(Lane4::splat_f32(0.5))
        .add(Lane4::splat_f32(state.lod_bias))
        .max(Lane4::splat_f32(state.min_lod))
        .min(Lane4::splat_f32(state.max_lod))
        // `f32::MAX` keeps an infinite rho finite, as the scalar `fast_log2_f32` did.
        .min(Lane4::splat_f32(f32::MAX));
    let (lo, hi, frac) = mip_levels_4(lod, state.mip_filter, max);
    // `lod <= 0` (or a non-finite one) selects the mag filter, as `sample_levels_quad` does.
    let mag_bits = mag_bits_4(lod);
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = uniform_mip_plan(qm, lo, hi, mag_bits, first, low_level, high_level, state);
    if !uniform {
        if !sample_2d_mip_16_divergent::<POT>(levels, state, u, v, qm, lo, hi, mag_bits, frac, out)
        {
            sample_2d_16_slow(state, levels, u, v, active, out);
        }
        return;
    }
    if !sample_2d_mip_16_uniform::<POT>(
        levels,
        state,
        u,
        v,
        qm,
        only_filter,
        low_level,
        high_level,
        frac,
        out,
    ) {
        sample_2d_16_slow(state, levels, u, v, active, out);
    }
}

/// Uniform-level arm of [`sample_2d_lod_16_fast`]; false hands off to the slow path.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_16_fast_uniform<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    clamped_lod: &[Lane4; 4],
    qm: u8,
    filter: FilterMode,
    low_level: usize,
    high_level: usize,
    max_f: f32,
    out: &mut [Lane16; 4],
) -> bool {
    let kind = gather_kind::<POT>();
    let Some(low) = levels.get(low_level) else {
        return false;
    };
    if low_level == high_level {
        return sample_fast_level_4quads::<POT>(low, state, filter, u, v, qm, out);
    }
    let Some(high) = levels.get(high_level) else {
        return false;
    };
    let (Some(low), Some(high)) = (fast_level(kind, low, state), fast_level(kind, high, state))
    else {
        return false;
    };
    // Sample both levels with the 16-wide kernel, then blend with unfused `a + (b - a) * f`.
    fast_level_quads(&low, filter, u, v, qm, out);
    let mut high_out = [Lane16::zero(); 4];
    fast_level_quads(&high, filter, u, v, qm, &mut high_out);
    for (q, &clamped) in clamped_lod.iter().enumerate() {
        if qm & (1 << q) == 0 {
            continue;
        }
        let f = lod_quad_frac_clamped(clamped, low_level, max_f);
        write_lerp_into(out, q, quad_color(out, q), quad_color(&high_out, q), f);
    }
    true
}

/// Fast 16-wide explicit-LOD RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(never)]
#[allow(clippy::needless_range_loop)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_16_fast<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    let max = levels.len().saturating_sub(1);
    let max_f = max as f32;
    // POM and steep-POM fetch at `lod <= 0`: one mag-filtered level-0 kernel for the whole
    // batch, with no per-lane clamp, level select, or blend.
    if state.base_level == 0 && state.min_lod <= 0.0 && lod_le_zero(lod, qm) {
        let Some(level) = levels.first() else {
            return false;
        };
        return sample_fast_level_4quads::<POT>(level, state, state.mag_filter, u, v, qm, out);
    }
    let clamped: [Lane4; 4] = core::array::from_fn(|q| clamp_lod_lane4(lod.0[q], state));
    // A uniform positive integer LOD is one level in every mip mode, so it needs no blend.
    if state.mip_filter != MipFilterMode::None {
        if let Some(idx) = uniform_integer_lod_clamped(&clamped, qm, max) {
            let Some(level) = levels.get(idx) else {
                return false;
            };
            return sample_fast_level_4quads::<POT>(level, state, state.min_filter, u, v, qm, out);
        }
    }
    let Some((lo, hi, mag_bits)) =
        lod_plan_4quads_clamped(&clamped, state.mip_filter, state, max, qm)
    else {
        return false;
    };
    let first = (qm.trailing_zeros() as usize) & 3;
    let only_filter = mip_filter(mag_bits, first, state);
    let low_level = packed_level_at(lo, first);
    let high_level = packed_level_at(hi, first);
    let uniform = same_level_plan(
        qm,
        0,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        1,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        2,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    ) && same_level_plan(
        qm,
        3,
        mag_bits,
        lo,
        hi,
        only_filter,
        low_level,
        high_level,
        state,
    );
    if !uniform {
        return sample_2d_lod_16_fast_divergent::<POT>(
            levels, state, u, v, &clamped, qm, lo, hi, mag_bits, max, out,
        );
    }
    sample_2d_lod_16_fast_uniform::<POT>(
        levels,
        state,
        u,
        v,
        &clamped,
        qm,
        only_filter,
        low_level,
        high_level,
        max_f,
        out,
    )
}

/// Cold divergent-level arm of [`sample_2d_lod_16_fast`]; false hands off to the slow path.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_16_fast_divergent<const POT: bool>(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    clamped_lod: &[Lane4; 4],
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    max: usize,
    out: &mut [Lane16; 4],
) -> bool {
    let mut done = 0u8;
    for first in 0..4 {
        if qm & (1 << first) == 0 || done & (1 << first) != 0 {
            continue;
        }
        let key = (
            mip_filter(mag_bits, first, state),
            packed_level_at(lo, first),
            packed_level_at(hi, first),
        );
        let mut group = 0u8;
        for q in 0..4 {
            if qm & (1 << q) != 0
                && (
                    mip_filter(mag_bits, q, state),
                    packed_level_at(lo, q),
                    packed_level_at(hi, q),
                ) == key
            {
                group |= 1 << q;
            }
        }
        done |= group;
        let mut low = None;
        if !fast_level_at_into::<POT>(levels, key.1, state, &mut low) {
            return false;
        }
        let Some(low) = &low else {
            return false;
        };
        let mut high = None;
        if key.1 != key.2 && !fast_level_at_into::<POT>(levels, key.2, state, &mut high) {
            return false;
        }
        for (q, &clamped) in clamped_lod.iter().enumerate() {
            if group & (1 << q) == 0 {
                continue;
            }
            match &high {
                None => fast_level_color_into_at(low, key.0, u, v, out, q),
                Some(high) => {
                    sample_2d_lod_16_divergent_blend(
                        low, high, key.0, u, v, clamped, q, key.1, max as f32, out,
                    );
                }
            }
        }
    }
    true
}

/// Fast 16-wide explicit-LOD POT RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_pot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    sample_2d_lod_16_fast::<true>(levels, state, u, v, lod, qm, out)
}

/// Fast 16-wide explicit-LOD NPOT RGBA8 path; false hands the batch to the per-lane sampler.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_lod_npot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    sample_2d_lod_16_fast::<false>(levels, state, u, v, lod, qm, out)
}

/// Mipmapped POT RGBA8 batch: the base-level kernels `sample_2d_16` calls directly.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_pot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    sample_2d_mip_16::<true>(levels, state, base, u, v, qm, active, out);
}

/// Mipmapped NPOT RGBA8 batch, on the same kernels with a row-major gather.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_mip_npot_16(
    levels: &[MipLevel],
    state: &SamplerState,
    base: (u32, u32),
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    sample_2d_mip_16::<false>(levels, state, base, u, v, qm, active, out);
}

/// Per-lane explicit-LOD fallback for one batch, used when a quad straddles mip levels.
#[cold]
#[inline(never)]
pub(super) fn sample_2d_lod_16_quads(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    lod: &Lane16,
    out: &mut [Lane16; 4],
    qm: u8,
) {
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        let color = tex.sample_2d_lod(state, u.0[q], v.0[q], lod.0[q]);
        write_quad_into(out, q, color);
    }
}

/// Four-lane `log2` over the same clamped degree-8 polynomial the per-quad LOD uses, so the
/// batch and the reference agree bit for bit on every target.
#[inline(always)]
pub(super) fn quad_log2(x: Lane4) -> Lane4 {
    fast_log2_lane4(x)
}

/// Lane `q` of a `Lane4` as a scalar, with `q` masked into range.
#[inline(always)]
pub(super) fn lane_f32(x: Lane4, q: usize) -> f32 {
    let v = x.to_f32s();
    match q & 3 {
        0 => v[0],
        1 => v[1],
        2 => v[2],
        _ => v[3],
    }
}

/// Packs four per-quad level indices (`0..32`) into one `u32`, one byte per quad.
#[inline(always)]
pub(super) fn pack_levels4(levels: Lane4) -> u32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Callers clamp to `0..=max` and zero non-positive lanes, so the trunc is exact.
        let i = crate::math::trunc_i32_bounded_v128(levels.0);
        let packed = i8x16_shuffle::<0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12, 0, 4, 8, 12>(i, i);
        i32x4_extract_lane::<0>(packed) as u32
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = levels.to_f32s();
        let b = |i: usize| (v[i] as u32) & 0xff;
        b(0) | (b(1) << 8) | (b(2) << 16) | (b(3) << 24)
    }
}

/// `bit q` set when quad `q`'s LOD is non-finite or `<= 0`, selecting the mag filter.
#[inline(always)]
pub(super) fn mag_bits_4(lod: Lane4) -> u8 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let zero = Lane4::zero();
        lod.le(zero).or(lod.ne(lod)).bitmask() as u8
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let l = lod.to_f32s();
        let mut bits = 0u8;
        for (q, v) in l.iter().enumerate() {
            if !v.is_finite() || *v <= 0.0 {
                bits |= 1 << q;
            }
        }
        bits
    }
}

/// True when every active quad shares one `(filter, low, high)` mip plan.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn uniform_mip_plan(
    qm: u8,
    lo: u32,
    hi: u32,
    mag_bits: u8,
    first: usize,
    low_level: usize,
    high_level: usize,
    state: &SamplerState,
) -> bool {
    let filter_ok = state.min_filter == state.mag_filter || {
        let first_bit = (mag_bits >> (first & 3)) & 1;
        let expected = if first_bit != 0 { qm } else { 0 };
        (mag_bits & qm) == expected
    };
    let active_bytes = ((qm & 1) as u32)
        | (((qm >> 1) & 1) as u32) << 8
        | (((qm >> 2) & 1) as u32) << 16
        | (((qm >> 3) & 1) as u32) << 24;
    let byte_mask = active_bytes * 0xff;
    let low_splat = (low_level as u32) * 0x0101_0101;
    let high_splat = (high_level as u32) * 0x0101_0101;
    filter_ok && ((lo ^ low_splat) & byte_mask) == 0 && ((hi ^ high_splat) & byte_mask) == 0
}

/// Extracts quad `q`'s level index from the packed four-byte form.
#[inline(always)]
pub(super) fn packed_level_at(packed: u32, q: usize) -> usize {
    ((packed >> ((q & 3) * 8)) & 0xff) as usize
}

/// Filter chosen for quad `q` from the mag-bit mask and the sampler's two filters.
#[inline(always)]
pub(super) fn mip_filter(mag_bits: u8, q: usize, state: &SamplerState) -> FilterMode {
    if mag_bits & (1 << (q & 3)) != 0 {
        state.mag_filter
    } else {
        state.min_filter
    }
}

/// Factor below `2 * mag_rho_sq` that keeps `log2` polynomial error under level `0.5`.
pub(super) const LEVEL0_RHO_SQ_MARGIN: f32 = 1.999;
/// Largest bias where a zero-rho `-63 + bias` analytic LOD still rounds to level 0.
pub(super) const ZERO_RHO_LEVEL0_MAX_BIAS: f32 = 63.5;

/// Pre-clamped quad LODs with the same lane clamp as [`SamplerState::clamp_lod`].
#[inline(always)]
pub(super) fn clamp_lod_lane4(lod: Lane4, state: &SamplerState) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let finite = lod.sub(lod).eq(Lane4::zero());
        // Rust `f32::max`/`min` match wasm `f32x4.max`/`min` on finite lanes, not pmin/pmax.
        let min = Lane4(core::arch::wasm32::f32x4_splat(state.min_lod));
        let max = Lane4(core::arch::wasm32::f32x4_splat(state.max_lod));
        let clamped = Lane4(core::arch::wasm32::f32x4_min(
            core::arch::wasm32::f32x4_max(lod.0, min.0),
            max.0,
        ));
        Lane4::select(finite, clamped, lod)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let v = lod.to_f32s();
        Lane4::from_f32s(
            state.clamp_lod(v[0]),
            state.clamp_lod(v[1]),
            state.clamp_lod(v[2]),
            state.clamp_lod(v[3]),
        )
    }
}

/// Per-quad explicit-LOD plan: `(mag, lo, hi)`; `None` when lanes straddle a level.
#[cfg(test)]
pub(super) fn lod_quad_plan(
    lod: Lane4,
    mip: MipFilterMode,
    state: &SamplerState,
    max: usize,
) -> Option<(bool, u8, u8)> {
    let clamped = [
        clamp_lod_lane4(lod, state),
        Lane4::zero(),
        Lane4::zero(),
        Lane4::zero(),
    ];
    let (lo, hi, mag_bits) = lod_plan_4quads_clamped(&clamped, mip, state, max, 1)?;
    Some((mag_bits & 1 != 0, lo as u8, hi as u8))
}

/// Plans all four quads' explicit-LOD `(lo, hi, mag_bits)`; `None` when a quad straddles.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn lod_plan_4quads(
    lod: &Lane16,
    mip: MipFilterMode,
    state: &SamplerState,
    max: usize,
    qm: u8,
) -> Option<(u32, u32, u8)> {
    let clamped: [Lane4; 4] = core::array::from_fn(|q| clamp_lod_lane4(lod.0[q], state));
    lod_plan_4quads_clamped(&clamped, mip, state, max, qm)
}

/// Plans pre-clamped explicit-LOD quads as `(lo, hi, mag_bits)`; `None` when one straddles.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn lod_plan_4quads_clamped(
    clamped: &[Lane4; 4],
    mip: MipFilterMode,
    state: &SamplerState,
    max: usize,
    qm: u8,
) -> Option<(u32, u32, u8)> {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let half = Lane4::splat_f32(0.5);
    let max_lane = Lane4::splat_f32(max as f32);
    let mut lo = 0u32;
    let mut hi = 0u32;
    let mut mag_bits = 0u8;
    for (q, &lv) in clamped.iter().enumerate() {
        if qm & (1 << q) == 0 {
            continue;
        }
        let mag_mask = lv.sub(lv).eq(zero).not().or(lv.le(zero));
        let mags = mag_mask.bitmask() as u8 & 0xF;
        if mags == 0xF {
            mag_bits |= 1 << q;
            continue;
        }
        if mags != 0 {
            if state.min_filter != state.mag_filter || mip == MipFilterMode::Linear {
                return None;
            }
            if mip == MipFilterMode::None {
                continue;
            }
        }
        if mip == MipFilterMode::None {
            continue;
        }
        let c = Lane4::select(mag_mask, zero, lv.min(max_lane));
        let shift = (q & 3) * 8;
        match mip {
            MipFilterMode::Nearest => {
                let t = c.trunc();
                let bump = c.sub(t).ge(half);
                let idx = t.add(Lane4::select(bump, one, zero)).min(max_lane);
                let iv = idx.to_f32s();
                if iv[0] != iv[1] || iv[0] != iv[2] || iv[0] != iv[3] {
                    return None;
                }
                let i = (iv[0] as usize).min(max) as u32;
                lo |= i << shift;
                hi |= i << shift;
            }
            MipFilterMode::Linear => {
                let f = c.floor();
                let fv = f.to_f32s();
                if fv[0] != fv[1] || fv[0] != fv[2] || fv[0] != fv[3] {
                    return None;
                }
                let low = (fv[0] as usize).min(max);
                let high = (low + 1).min(max);
                lo |= (low as u32) << shift;
                hi |= (high as u32) << shift;
            }
            MipFilterMode::None => continue,
        }
    }
    Some((lo, hi, mag_bits))
}

/// Per-lane fraction of an explicit-LOD quad between `low` and the next level.
#[inline(always)]
pub(super) fn lod_quad_frac_clamped(clamped: Lane4, low: usize, max_f: f32) -> Lane4 {
    clamped
        .min(Lane4::splat_f32(max_f))
        .sub(Lane4::splat_f32(low as f32))
}

/// Per-lane fraction of an explicit-LOD quad between `low` and the next level.
#[inline(never)]
pub(super) fn lod_quad_frac(lod: Lane4, low: usize, state: &SamplerState, max_f: f32) -> Lane4 {
    let clamped = clamp_lod_lane4(lod, state);
    lod_quad_frac_clamped(clamped, low, max_f)
}

/// `(lo, hi, frac)` per quad for one batch LOD vector, matching `mip_levels` lane for lane.
#[inline(always)]
pub(super) fn mip_levels_4(lod: Lane4, mip: MipFilterMode, max: usize) -> (u32, u32, Lane4) {
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let top = Lane4::splat_f32(max as f32);
    // Non-finite and non-positive LODs select level 0, as `mip_levels` does.
    let positive = lod.gt(zero);
    let l = Lane4::select(positive, lod.max(zero).min(top), zero);
    let (lo, hi, frac) = match mip {
        MipFilterMode::None => (zero, zero, zero),
        MipFilterMode::Nearest => {
            let t = l.trunc();
            let bump = l.sub(t).ge(Lane4::splat_f32(0.5));
            let idx = t.add(Lane4::select(bump, one, zero)).min(top);
            (idx, idx, zero)
        }
        MipFilterMode::Linear => {
            let lo = l.floor();
            let hi = Lane4::select(positive, lo.add(one).min(top), lo);
            (lo, hi, l.sub(lo))
        }
    };
    (pack_levels4(lo), pack_levels4(hi), frac)
}

/// True when every active lane's explicit LOD is `<= 0`, the POM magnification case.
#[inline(always)]
pub(super) fn lod_le_zero(lod: &Lane16, qm: u8) -> bool {
    let zero = Lane4::zero();
    (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].le(zero).mask_all())
}

/// The one positive integer LOD every active lane clamps to, for the uniform-level bypass.
#[inline(always)]
pub(super) fn uniform_integer_lod_clamped(
    clamped: &[Lane4; 4],
    qm: u8,
    max: usize,
) -> Option<usize> {
    let mut level: Option<usize> = None;
    for (q, &lod) in clamped.iter().enumerate() {
        if qm & (1 << q) == 0 {
            continue;
        }
        let l = lod.to_f32s();
        let first = l[0];
        // A positive integer selects one level in every mip mode: `Nearest` rounds to it and
        // `Linear` blends it with the next at weight 0.
        if !(first.is_finite() && first >= 1.0) || first.trunc() != first {
            return None;
        }
        if l.iter().any(|&v| v != first) {
            return None;
        }
        let idx = (first as usize).min(max);
        match level {
            Some(p) if p != idx => return None,
            _ => level = Some(idx),
        }
    }
    level
}

/// The one positive integer LOD every active lane clamps to, for the uniform-level bypass.
#[inline(always)]
pub(super) fn uniform_integer_lod(
    lod: &Lane16,
    qm: u8,
    state: &SamplerState,
    max: usize,
) -> Option<usize> {
    let clamped: [Lane4; 4] = core::array::from_fn(|q| clamp_lod_lane4(lod.0[q], state));
    uniform_integer_lod_clamped(&clamped, qm, max)
}

/// One quad's trilinear POT linear sample written into `out[q]`; false when a level
/// is not POT RGBA8 with fast wraps.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_u8_trilinear_pot_quad_into(
    levels: &[MipLevel],
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    lod: f32,
    out: &mut [Lane16; 4],
    q: usize,
) -> bool {
    let Some(max) = levels.len().checked_sub(1) else {
        return false;
    };
    let l = if !lod.is_finite() || lod <= 0.0 {
        0.0
    } else {
        lod.min(max as f32)
    };
    let lo = (l.floor() as usize).min(max);
    let hi = if !lod.is_finite() || lod <= 0.0 {
        lo
    } else {
        (lo + 1).min(max)
    };
    let Some(low) = levels.get(lo).and_then(|level| pot_u8_linear(level, state)) else {
        return false;
    };
    if lo == hi {
        low.linear_into(u, v, out, q);
        return true;
    }
    let Some(high) = levels.get(hi).and_then(|level| pot_u8_linear(level, state)) else {
        return false;
    };
    let a = low.linear(u, v);
    high.linear_into(u, v, out, q);
    let f = Lane4::splat_f32(l - lo as f32);
    write_lerp_into(out, q, a, quad_color(out, q), f);
    true
}

/// Per-lane mixed-filter level-0 sampling into `out[q]`, outlined off the fast wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level0_lanes_filtered_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let us = u.to_f32s();
    let vs = v.to_f32s();
    let mag = state.mag_rho();
    let use_min = quad_use_min::<false>(&us, &vs, width, height, mag);
    let mut lanes = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut lanes, lane);
    }
    write_quad_into(out, q, lanes_from(lanes));
}

/// `sample_level0_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_level0_lanes_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if state.min_filter == state.mag_filter {
        sample_level_lanes_into(
            level,
            u,
            v,
            state.min_filter,
            state.wrap_s,
            state.wrap_t,
            out,
            q,
        );
        return;
    }
    sample_level0_lanes_filtered_into(level, state, u, v, width, height, out, q);
}

/// Per-lane mixed-filter single-level sampling into `out[q]`, outlined off the fast wrapper.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_single_level_lanes_filtered_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    let us = u.to_f32s();
    let vs = v.to_f32s();
    let mag_rho = state.mag_rho();
    let use_min = quad_use_min::<true>(&us, &vs, width, height, mag_rho);
    if use_min == 0 {
        sample_level_lanes_into_usvs(level, &us, &vs, state.mag_filter, wrap_s, wrap_t, out, q);
        return;
    }
    if use_min == 0xF {
        sample_level_lanes_into_usvs(level, &us, &vs, state.min_filter, wrap_s, wrap_t, out, q);
        return;
    }
    let mut lanes = [[0.0f32; 4]; 4];
    for lane in 0..4 {
        sample_level_lane_into(level, state, &us, &vs, use_min, &mut lanes, lane);
    }
    write_quad_into(out, q, lanes_from(lanes));
}

/// `sample_single_level_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_single_level_lanes_into(
    level: &MipLevel,
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    width: u32,
    height: u32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    if state.min_filter == state.mag_filter {
        sample_level_lanes_into(
            level,
            u,
            v,
            state.mag_filter,
            state.wrap_s,
            state.wrap_t,
            out,
            q,
        );
        return;
    }
    sample_single_level_lanes_filtered_into(level, state, u, v, width, height, out, q);
}

/// `sample_levels_quad` for one lane quad, writing `out[q]` without a return array.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_levels_lanes_into(
    levels: &[MipLevel],
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    lod: f32,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let (wrap_s, wrap_t) = (state.wrap_s, state.wrap_t);
    let Some(first) = levels.first() else {
        write_quad_into(out, q, [Lane4::zero(); 4]);
        return;
    };
    let lod = state.clamp_lod(lod);
    let color = if !lod.is_finite() || lod <= 0.0 {
        sample_level_lanes(first, u, v, state.mag_filter, wrap_s, wrap_t)
    } else {
        let max_level = levels.len().saturating_sub(1);
        let l = lod.min(max_level as f32);
        match state.mip_filter {
            MipFilterMode::None => {
                sample_level_lanes(first, u, v, state.min_filter, wrap_s, wrap_t)
            }
            MipFilterMode::Nearest => {
                let idx = (round_nonneg(l) as usize).min(max_level);
                match levels.get(idx) {
                    Some(level) => {
                        sample_level_lanes(level, u, v, state.min_filter, wrap_s, wrap_t)
                    }
                    None => [Lane4::zero(); 4],
                }
            }
            MipFilterMode::Linear => {
                let lo = (l.floor() as usize).min(max_level);
                let hi = (lo + 1).min(max_level);
                match levels.get(lo) {
                    None => [Lane4::zero(); 4],
                    Some(low) if hi == lo => {
                        sample_level_lanes(low, u, v, state.min_filter, wrap_s, wrap_t)
                    }
                    Some(low) => match levels.get(hi) {
                        None => sample_level_lanes(low, u, v, state.min_filter, wrap_s, wrap_t),
                        Some(high) => {
                            let f = Lane4::splat_f32(l - lo as f32);
                            sample_level_lanes_blend(
                                low,
                                high,
                                u,
                                v,
                                state.min_filter,
                                wrap_s,
                                wrap_t,
                                f,
                            )
                        }
                    },
                }
            }
        }
    };
    write_quad_into(out, q, color);
}

/// Implicit LOD of one slow-path quad, outlined so the slow loop keeps no vector log2.
#[inline(never)]
pub(super) fn sample_2d_16_slow_lod(
    state: &SamplerState,
    u: Lane4,
    v: Lane4,
    w: u32,
    h: u32,
) -> f32 {
    state.implicit_lod(u, v, w, h)
}

/// Implicit LOD of quad `q` loaded from the 16-lane inputs, keeping the load out of the
/// slow loop's frame.
#[inline(never)]
pub(super) fn sample_2d_16_slow_lod_quad(
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    q: usize,
    w: u32,
    h: u32,
) -> f32 {
    let q = q & 3;
    sample_2d_16_slow_lod(state, u.0[q], v.0[q], w, h)
}

/// One NPOT linear quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_slow_npot_quad(
    pixels: &[[u8; 4]],
    w: usize,
    h: u32,
    ws: AxisWrap,
    wt: AxisWrap,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    sample_u8_linear_npot_quad_into(pixels, w, h, u.0[q], v.0[q], ws, wt, out, q);
}

/// One trilinear POT quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_slow_trilinear_quad(
    state: &SamplerState,
    levels: &[MipLevel],
    w: u32,
    h: u32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    let lod = sample_2d_16_slow_lod(state, uq, vq, w, h);
    if !sample_u8_trilinear_pot_quad_into(levels, state, uq, vq, lod, out, q) {
        sample_levels_lanes_into(levels, state, uq, vq, lod, out, q);
    }
}

/// One general fallback quad written straight into `out`, loaded from the 16-lane inputs.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_slow_fallback_quad(
    level: &MipLevel,
    levels: &[MipLevel],
    state: &SamplerState,
    w: u32,
    h: u32,
    u: &Lane16,
    v: &Lane16,
    out: &mut [Lane16; 4],
    q: usize,
) {
    let q = q & 3;
    let (uq, vq) = (u.0[q], v.0[q]);
    if state.mip_filter == MipFilterMode::None {
        sample_level0_lanes_into(level, state, uq, vq, w, h, out, q);
    } else if levels.len() <= 1 {
        sample_single_level_lanes_into(level, state, uq, vq, w, h, out, q);
    } else {
        let lod = sample_2d_16_slow_lod(state, uq, vq, w, h);
        sample_levels_lanes_into(levels, state, uq, vq, lod, out, q);
    }
}

/// Everything `sample_2d_16` does past the POT linear fast paths, outlined so the hot
/// sampler keeps no mip and NPOT temporaries in its frame.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_slow(
    state: &SamplerState,
    levels: &[MipLevel],
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let Some(level) = levels.first() else { return };
    let (w, h) = (level.width, level.height);
    let qm = active_mask(active);
    if state.min_filter == FilterMode::Linear
        && state.mag_filter == FilterMode::Linear
        && !level.is_srgb()
        && !level.format.is_u8_integer()
        && !level.y_flipped()
    {
        if let (TexelData::U8(bytes), Some(ws), Some(wt)) = (
            &level.data,
            FastWrap::new(axis_wrap(w, state.wrap_s)),
            FastWrap::new(axis_wrap(h, state.wrap_t)),
        ) {
            if state.mip_filter == MipFilterMode::None || levels.len() <= 1 {
                let pixels = bytes.as_chunks::<4>().0;
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        continue;
                    }
                    sample_2d_16_slow_npot_quad(
                        pixels,
                        w as usize,
                        h,
                        ws.axis(),
                        wt.axis(),
                        u,
                        v,
                        out,
                        q,
                    );
                }
                return;
            }
            let mut level_index = None;
            let mut same = true;
            let max = levels.len() - 1;
            for q in 0..4 {
                if qm & (1 << q) == 0 {
                    continue;
                }
                let lod = sample_2d_16_slow_lod_quad(state, u, v, q, w, h);
                let index = batch_level(lod, state.mip_filter, max);
                match (level_index, index) {
                    (_, None) => {
                        same = false;
                        break;
                    }
                    (Some(a), Some(b)) if a != b => {
                        same = false;
                        break;
                    }
                    (_, Some(b)) => level_index = Some(b),
                }
            }
            if same {
                if let Some(selected) = level_index.and_then(|i| levels.get(i)) {
                    let (sw, sh) = (selected.width, selected.height);
                    if let (TexelData::U8(data), Some(sws), Some(swt)) = (
                        &selected.data,
                        FastWrap::new(axis_wrap(sw, state.wrap_s)),
                        FastWrap::new(axis_wrap(sh, state.wrap_t)),
                    ) {
                        if sw.is_power_of_two() && sh.is_power_of_two() {
                            sample_u8_linear_pot_4quads(
                                data.as_chunks::<4>().0,
                                sw,
                                sh,
                                sws,
                                swt,
                                u,
                                v,
                                qm,
                                out,
                            );
                            return;
                        }
                    }
                }
            }
            if state.mip_filter == MipFilterMode::Linear
                && w.is_power_of_two()
                && h.is_power_of_two()
            {
                for q in 0..4 {
                    if qm & (1 << q) == 0 {
                        continue;
                    }
                    sample_2d_16_slow_trilinear_quad(state, levels, w, h, u, v, out, q);
                }
                return;
            }
        }
    }
    for q in 0..4 {
        if qm & (1 << q) == 0 {
            continue;
        }
        sample_2d_16_slow_fallback_quad(level, levels, state, w, h, u, v, out, q);
    }
}
