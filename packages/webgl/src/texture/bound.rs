// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::cube_face16::CUBE_FACE16_BATCH;
use super::*;

/// Unit-level 2D sampler dispatch metadata resolved once at bind time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sampler2DPlan<'a> {
    pub(super) levels: &'a [MipLevel],
    pub(super) dims: (u32, u32),
    pub(super) single: bool,
    pub(super) min_mag_equal: bool,
    pub(super) pot: bool,
    pub(super) srgb: bool,
    /// Base level resolved for the wide kernels, or `None` when its storage has none.
    pub(super) fast: Option<FastLevel<'a>>,
    /// True when the POT kernel must mirror `v` for a y-flipped level.
    pub(super) flip_v: bool,
    /// Single-level batch kernel chosen here, so a batch never re-reads the sampler state.
    pub(super) sample_fn: Sample2D16Fn,
}

impl<'a> Sampler2DPlan<'a> {
    pub(super) fn resolve(tex: &'a Texture, state: &SamplerState) -> Option<Self> {
        let (levels, dims) = tex.level_window(0, state)?;
        let (w, h) = dims;
        if w == 0 || h == 0 {
            return None;
        }
        let first = levels.first()?;
        let single = state.mip_filter == MipFilterMode::None || levels.len() <= 1;
        let min_mag_equal = state.min_filter == state.mag_filter;
        let fast = any_fast_level(first, state);
        Some(Self {
            levels,
            dims,
            single,
            min_mag_equal,
            pot: first.width.is_power_of_two() && first.height.is_power_of_two(),
            srgb: levels.iter().any(|level| level.is_srgb()),
            fast,
            flip_v: matches!(fast, Some(FastLevel::Pot(_) | FastLevel::Npot(_)))
                && first.y_flipped(),
            sample_fn: if single && min_mag_equal {
                hot_sample_fn(state, first, fast)
            } else {
                sample_fallback_16
            },
        })
    }
}

/// Up to `MAX_SAMPLERS` bound textures and their sampler state.
#[derive(Debug)]
pub struct BoundSamplers<'a> {
    pub units: [Option<(&'a Texture, SamplerState)>; MAX_SAMPLERS],
    pub(crate) plans: [Option<Sampler2DPlan<'a>>; MAX_SAMPLERS],
}

/// Implicit-LOD offset for a 4x4 super-quad: its four lane centres are 2 pixels apart, so
/// the sampled `rho` is twice the per-pixel value and `log2(rho)` is one level too high.
pub const SUPER_QUAD_LOD_BIAS: f32 = -1.0;

/// `2^x` for the whole biases `set_coarse_lod` uses, with the libm call kept out of line
/// so hot mixed-filter paths carry no vector values across a call.
#[inline(always)]
pub(super) fn exp2_bias_exact(x: f32) -> f32 {
    if x == 0.0 {
        1.0
    } else if x == 1.0 {
        2.0
    } else if x == 2.0 {
        4.0
    } else {
        exp2_libm(x)
    }
}

/// Out-of-line `2^x` for non-whole bias values.
#[cold]
#[inline(never)]
pub(super) fn exp2_libm(x: f32) -> f32 {
    x.exp2()
}

/// Copies `state` with `bias` added to its implicit-LOD offset; `0.0` returns it unchanged.
#[inline(always)]
pub(super) fn with_lod_bias(state: &SamplerState, bias: f32) -> SamplerState {
    let mut state = *state;
    if bias != 0.0 {
        state.lod_bias += bias;
    }
    state
}

/// The 16-wide implicit-LOD 2D sampler body, on a borrowed sampler state.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_bound(
    tex: &Texture,
    state: &SamplerState,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let Some(plan) = Sampler2DPlan::resolve(tex, state) else {
        fill_missing(active, out);
        return;
    };
    sample_2d_16_bound_plan(state, &plan, u, v, active, out);
}

/// The 4-bit quad mask of `active`; `0` means the whole batch is inactive and writes nothing.
#[inline(always)]
fn quad_mask(active: &Lane16, out: &mut [Lane16; 4]) -> u8 {
    if active.mask_all() {
        return 0xF;
    }
    let qm = active_mask(active);
    if qm != 0 {
        clear_inactive_mask(qm, out);
    }
    qm
}

/// One 16-wide single-level batch kernel; false means the general body must run instead.
pub(super) type Sample2D16Fn =
    fn(&SamplerState, &Sampler2DPlan<'_>, &Lane16, &Lane16, u8, &mut [Lane16; 4]) -> bool;

/// Pre-resolved 16-wide implicit-LOD 2D body: resolves the quad mask, then calls the kernel.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_bound_plan(
    state: &SamplerState,
    plan: &Sampler2DPlan<'_>,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let qm = quad_mask(active, out);
    if qm != 0 && !(plan.sample_fn)(state, plan, u, v, qm, out) {
        sample_2d_16_general(state, plan, u, v, active, qm, out);
    }
}

/// General 16-wide implicit-LOD 2D body: sRGB, packed, mipmapped and dual-filter batches.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_general(
    state: &SamplerState,
    plan: &Sampler2DPlan<'_>,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) {
    let levels = plan.levels;
    let (w, h) = plan.dims;
    let Some(level) = levels.first() else {
        fill_missing(active, out);
        return;
    };
    // One level and matching filters take the widest kernel; any mip-filtered batch on a
    // level with a kernel goes to the batched mip sampler, which picks the level per quad.
    if plan.single && plan.min_mag_equal {
        let filter = state.min_filter;
        if let Some(fast) = plan.fast {
            let v_flipped;
            let v = if matches!(fast, FastLevel::Pot(_)) && level.y_flipped() {
                v_flipped = Lane16::splat_f32(1.0).sub(*v);
                &v_flipped
            } else {
                v
            };
            fast.quads(filter, u, v, qm, out);
            return;
        } else if level.is_srgb()
            && sample_srgb_u8_level_4quads(level, state, filter, u, v, qm, out)
        {
            return;
        }
        // HDR colour and depth shadow maps are F32/F16 storage: one reachable level takes
        // the same integer taps and SIMD bilerp instead of four scalar `sample_level` calls.
        if sample_f32_level_4quads(level, state, filter, u, v, qm, out)
            || sample_depth_level_4quads(level, state, filter, u, v, qm, out)
            || sample_f16_level_4quads(level, state, filter, u, v, qm, out)
        {
            return;
        }
        sample_2d_16_slow(state, levels, u, v, active, out);
        return;
    }
    if !plan.single
        && level.is_srgb()
        && sample_2d_mip_srgb_16(levels, state, (w, h), u, v, qm, out)
    {
        return;
    }
    if !plan.single {
        if let Some(kind) = plan.fast.map(|fast| fast.kind()) {
            match kind {
                GatherKind::Pot => {
                    sample_2d_mip_pot_16(levels, state, (w, h), u, v, qm, active, out)
                }
                GatherKind::Npot => {
                    sample_2d_mip_npot_16(levels, state, (w, h), u, v, qm, active, out)
                }
            }
            return;
        }
    }
    sample_2d_16_slow(state, levels, u, v, active, out);
}

/// Picks the single-level batch kernel for a resolved base level, once per bind.
fn hot_sample_fn(
    state: &SamplerState,
    level: &MipLevel,
    fast: Option<FastLevel<'_>>,
) -> Sample2D16Fn {
    let linear = state.min_filter == FilterMode::Linear;
    match fast {
        Some(FastLevel::Pot(_)) if linear => sample_pot_linear_16,
        Some(FastLevel::Pot(_)) => sample_pot_nearest_16,
        Some(FastLevel::Npot(_)) if linear => sample_npot_linear_16,
        Some(FastLevel::Npot(_)) => sample_npot_nearest_16,
        Some(FastLevel::Packed(_)) => sample_fallback_16,
        None if level.is_srgb() => sample_fallback_16,
        None => match &level.data {
            TexelData::F32(_) => sample_f32_16,
            TexelData::Depth(_) => sample_depth_16,
            TexelData::F16(_) => sample_f16_16,
            _ => sample_fallback_16,
        },
    }
}

/// Defines one single-level batch kernel; the body returns whether it wrote the batch.
macro_rules! batch_2d_16 {
    ($name:ident, |$state:ident, $plan:ident, $u:ident, $v:ident, $qm:ident, $out:ident| $body:block) => {
        #[inline(never)]
        #[allow(clippy::too_many_arguments)]
        fn $name(
            $state: &SamplerState,
            $plan: &Sampler2DPlan<'_>,
            $u: &Lane16,
            $v: &Lane16,
            $qm: u8,
            $out: &mut [Lane16; 4],
        ) -> bool {
            $body
        }
    };
}

/// Defines one POT RGBA8 batch kernel: the y-flip is already decided by `plan.flip_v`.
macro_rules! pot_batch_16 {
    ($name:ident, $kernel:ident) => {
        batch_2d_16!($name, |_state, plan, u, v, qm, out| {
            let Some(FastLevel::Pot(pot)) = plan.fast else {
                return false;
            };
            let v_flipped;
            let v = if plan.flip_v {
                v_flipped = Lane16::splat_f32(1.0).sub(*v);
                &v_flipped
            } else {
                v
            };
            $kernel(pot.pixels, pot.w, pot.h, pot.ws, pot.wt, u, v, qm, out);
            true
        });
    };
}

pot_batch_16!(sample_pot_linear_16, sample_u8_linear_pot_4quads);
pot_batch_16!(sample_pot_nearest_16, sample_u8_nearest_pot_4quads);

/// Defines one NPOT RGBA8 batch kernel on the level resolved at bind time.
macro_rules! npot_batch_16 {
    ($name:ident, $kernel:ident) => {
        batch_2d_16!($name, |_state, plan, u, v, qm, out| {
            let Some(FastLevel::Npot(npot)) = plan.fast else {
                return false;
            };
            let v_flipped;
            let v = if plan.flip_v {
                v_flipped = Lane16::splat_f32(1.0).sub(*v);
                &v_flipped
            } else {
                v
            };
            $kernel(npot.pixels, npot.w, npot.h, npot.ws, npot.wt, u, v, qm, out);
            true
        });
    };
}

npot_batch_16!(sample_npot_linear_16, sample_u8_linear_npot_4quads);
npot_batch_16!(sample_npot_nearest_16, sample_u8_nearest_npot_4quads);

batch_2d_16!(sample_fallback_16, |_state, _plan, _u, _v, _qm, _out| {
    false
});

batch_2d_16!(sample_f32_16, |state, plan, u, v, qm, out| {
    plan.levels
        .first()
        .is_some_and(|level| sample_f32_level_4quads(level, state, state.min_filter, u, v, qm, out))
});

batch_2d_16!(sample_depth_16, |state, plan, u, v, qm, out| {
    plan.levels.first().is_some_and(|level| {
        sample_depth_level_4quads(level, state, state.min_filter, u, v, qm, out)
    })
});

batch_2d_16!(sample_f16_16, |state, plan, u, v, qm, out| {
    plan.levels
        .first()
        .is_some_and(|level| sample_f16_level_4quads(level, state, state.min_filter, u, v, qm, out))
});

/// Coarse-LOD biased variant of [`sample_2d_16_bound_plan`], outlined so the hot path keeps
/// no biased `SamplerState` in its frame.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_2d_16_biased(
    tex: &Texture,
    state: &SamplerState,
    plan: &Sampler2DPlan<'_>,
    bias: f32,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let biased = with_lod_bias(state, bias);
    sample_2d_16_bound_plan(&biased, plan, u, v, active, out);
    swizzle_depth_16(out, tex.depth_red_only(&biased));
}

/// The 16-wide cube sampler body, on a borrowed sampler state.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_16_bound(
    tex: &Texture,
    state: &SamplerState,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let qm = active_mask_clear(active, out);
    if qm == 0 {
        return;
    }
    if CUBE_FACE16_BATCH[usize::from(qm & 1)](tex, state, x, y, z, None, qm, out) {
        return;
    }
    let multi = (qm & (qm - 1)) != 0;
    for q in 0..4 {
        let bit = 1u8 << q;
        if qm & bit == 0 {
            continue;
        }
        if multi && CUBE_FACE16_BATCH[usize::from(bit & 1)](tex, state, x, y, z, None, bit, out) {
            continue;
        }
        tex.sample_cube_quad_into(state, x.0[q], y.0[q], z.0[q], out, q);
    }
}

/// Coarse-LOD biased variant of [`sample_cube_16_bound`].
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn sample_cube_16_biased(
    tex: &Texture,
    state: &SamplerState,
    bias: f32,
    x: &Lane16,
    y: &Lane16,
    z: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    let biased = with_lod_bias(state, bias);
    sample_cube_16_bound(tex, &biased, x, y, z, active, out);
    swizzle_depth_16(out, tex.depth_red_only(&biased));
}

impl<'a> BoundSamplers<'a> {
    pub fn new() -> Self {
        Self {
            units: [None; MAX_SAMPLERS],
            plans: [None; MAX_SAMPLERS],
        }
    }

    /// Sets the implicit-LOD offset on every bound unit. `true` selects the 4x4 super-quad
    /// bias; `false` restores the per-pixel 2x2 behaviour, the default for every draw.
    pub fn set_coarse_lod(&mut self, enabled: bool) {
        let bias = if enabled { SUPER_QUAD_LOD_BIAS } else { 0.0 };
        for (_, state) in self.units.iter_mut().flatten() {
            state.lod_bias = bias;
        }
    }

    /// True when a bound sampler samples mipmaps or uses different min/mag filters, so its
    /// implicit LOD reads lane derivatives. A `false` draw needs no 4x4 helper lanes.
    pub fn any_mip_or_dual_filter(&self) -> bool {
        self.units.iter().flatten().any(|(_, state)| {
            state.mip_filter != MipFilterMode::None || state.min_filter != state.mag_filter
        })
    }

    /// True when a bound sampler reads exact texels or depth compare values, which a 2x2
    /// quad-centre sample cannot reconstruct: `NEAREST` filters, shadow compare modes,
    /// integer textures, or array/3D samplers whose implicit LOD reads lane spacing (the
    /// coarse-VRS 2-pixel bias is only plumbed through the 2D and cube entry points).
    pub fn has_vrs_incompatible_sampler(&self) -> bool {
        self.units.iter().flatten().any(|(tex, state)| {
            state.min_filter == FilterMode::Nearest
                || state.mag_filter == FilterMode::Nearest
                || state.compare_mode != 0
                || tex
                    .level_format(0, state.base_level)
                    .is_some_and(TexFormat::is_integer)
                || (matches!(tex.target, TextureTarget::Tex2DArray | TextureTarget::Tex3D)
                    && (state.mip_filter != MipFilterMode::None
                        || state.min_filter != state.mag_filter))
        })
    }

    /// The 16-wide implicit-LOD 2D sampler with an extra LOD `bias` on every bound unit.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_2d_16_at(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        let Some((tex, state)) = self.get(sampler) else {
            fill_missing(active, out);
            return;
        };
        let cached = self.plan(sampler);
        let fallback = cached
            .is_none()
            .then(|| Sampler2DPlan::resolve(tex, state))
            .flatten();
        let Some(plan) = cached.or(fallback.as_ref()) else {
            sample_2d_16_bound(tex, state, u, v, active, out);
            swizzle_depth_16(out, tex.depth_red_only(state));
            return;
        };
        if bias == 0.0 {
            let qm = quad_mask(active, out);
            if qm != 0 && !(plan.sample_fn)(state, plan, u, v, qm, out) {
                sample_2d_16_general(state, plan, u, v, active, qm, out);
            }
            swizzle_depth_16(out, tex.depth_red_only(state));
        } else {
            sample_2d_16_biased(tex, state, plan, bias, u, v, active, out);
        }
    }

    /// The 16-wide implicit-LOD cube sampler with an extra LOD `bias` on every bound unit.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_cube_16_at(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        let Some((tex, state)) = self.get(sampler) else {
            fill_missing(active, out);
            return;
        };
        if tex.faces.len() < 6 || !tex.has_base_texels() {
            fill_missing(active, out);
            return;
        }
        if bias == 0.0 {
            sample_cube_16_bound(tex, state, x, y, z, active, out);
        } else {
            sample_cube_16_biased(tex, state, bias, x, y, z, active, out);
        }
        swizzle_depth_16(out, tex.depth_red_only(state));
    }

    /// Applies the WebGL 2 `(D, 0, 0, 1)` swizzle to a sampled 16-lane batch on `slot`.
    #[inline(always)]
    pub(super) fn swizzle_depth_slot(&self, slot: usize, out: &mut [Lane16; 4]) {
        let red_only = self
            .get_slot(slot)
            .is_some_and(|(tex, state)| tex.depth_red_only(state));
        swizzle_depth_16(out, red_only);
    }

    /// Applies the WebGL 2 `(D, 0, 0, 1)` swizzle to a sampled 16-lane batch on `sampler`.
    #[inline(always)]
    pub(super) fn swizzle_depth_unit(&self, sampler: u8, out: &mut [Lane16; 4]) {
        let red_only = self
            .get(sampler)
            .is_some_and(|(tex, state)| tex.depth_red_only(state));
        swizzle_depth_16(out, red_only);
    }

    /// Binds `tex` to `unit`; returns false when `unit` is out of range.
    pub fn bind(&mut self, unit: u8, tex: &'a Texture, state: SamplerState) -> bool {
        let idx = unit as usize;
        match self.units.get_mut(idx) {
            Some(slot) => {
                *slot = Some((tex, state));
                if let Some(plan) = self.plans.get_mut(idx) {
                    *plan = Sampler2DPlan::resolve(tex, &state);
                }
                true
            }
            None => false,
        }
    }

    pub(super) fn plan(&self, unit: u8) -> Option<&Sampler2DPlan<'a>> {
        self.plan_slot(unit as usize)
    }

    pub(super) fn plan_slot(&self, unit: usize) -> Option<&Sampler2DPlan<'a>> {
        self.plans.get(unit).and_then(|plan| plan.as_ref())
    }

    pub(super) fn get(&self, unit: u8) -> Option<(&'a Texture, &SamplerState)> {
        self.units
            .get(unit as usize)
            .and_then(|slot| slot.as_ref())
            .map(|(tex, state)| (*tex, state))
    }

    /// Slot lookup for the wide entry points, which address units as `usize`.
    pub(super) fn get_slot(&self, unit: usize) -> Option<(&'a Texture, &SamplerState)> {
        self.units
            .get(unit)
            .and_then(|slot| slot.as_ref())
            .map(|(tex, state)| (*tex, state))
    }

    /// Cube sampling at an explicit per-lane LOD, including trilinear mip blends.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if tex.faces.len() < 6 || !tex.has_base_texels() {
            fill_missing(active, out);
            return;
        }
        if qm == 0 {
            return;
        }
        if CUBE_FACE16_BATCH[2 + usize::from(qm & 1)](tex, state, x, y, z, Some(lod), qm, out) {
            swizzle_depth_16(out, tex.depth_red_only(state));
            return;
        }
        let multi = (qm & (qm - 1)) != 0;
        for q in 0..4 {
            let bit = 1u8 << q;
            if qm & bit == 0 {
                continue;
            }
            if multi
                && CUBE_FACE16_BATCH[2 + usize::from(bit & 1)](
                    tex,
                    state,
                    x,
                    y,
                    z,
                    Some(lod),
                    bit,
                    out,
                )
            {
                continue;
            }
            tex.sample_cube_lod_quad_into(state, x, y, z, lod, out, q);
        }
        swizzle_depth_16(out, tex.depth_red_only(state));
    }

    /// `sampler2DShadow`: compares each lane's reference against the stored depth.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        let Some((tex, state)) = self.get_slot(slot) else {
            return Lane16([Lane4::zero(); 4]);
        };
        sample_2d_shadow_16_impl(tex, state, u, v, ref_z, active)
    }

    /// `samplerCubeShadow`: compares each lane's reference against the selected cube face depth.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_cube_shadow_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        let Some((tex, state)) = self.get_slot(slot) else {
            return Lane16([Lane4::zero(); 4]);
        };
        sample_cube_shadow_16_impl(tex, state, x, y, z, ref_z, active)
    }

    /// `sampler2DArrayShadow`: compares each lane's reference against the selected layer depth.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_array_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        let Some((tex, state)) = self.get_slot(slot) else {
            return Lane16([Lane4::zero(); 4]);
        };
        sample_2d_array_shadow_16_impl(tex, state, u, v, layer, ref_z, active)
    }

    /// `sampler2DArray` sampling with a per-lane layer index.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_array_batch(slot, u, v, layer, None, active, out);
        self.swizzle_depth_slot(slot, out);
    }

    /// `sampler2DArray` sampling at an explicit per-lane LOD.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_array_batch(slot, u, v, layer, Some(lod), active, out);
        self.swizzle_depth_slot(slot, out);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_array_batch(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: Option<&Lane16>,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if qm == 0 {
            return;
        }
        // An implicit-LOD array sample derives its LOD from the s/t derivatives only; the
        // layer coordinate selects a layer and never scales the mip footprint.
        let implicit;
        let lod = match lod {
            Some(lod) => Some(lod),
            None => {
                let (w, h) = tex.sampled_base_dims(0, state);
                implicit = implicit_lod_volume(state, (w, h, 1), u, v, None, qm);
                Some(&implicit)
            }
        };
        // One layer for the whole batch is the common CSM/terrain/atlas draw: slice that
        // layer and run the 16-wide kernels on it instead of four scalar lane samples.
        if let Some((levels, _)) = tex.level_window(0, state) {
            if let Some(first) = levels.first() {
                if let Some(layer_i) = uniform_array_layer(layer, qm, first.depth.max(1)) {
                    let max = levels.len().saturating_sub(1);
                    // `sample_array_lane` reads level 0 at `lod <= 0` and one level otherwise.
                    let level = if lod.is_none() || lod.is_some_and(|l| lod_le_zero(l, qm)) {
                        (state.min_lod <= 0.0).then_some((0, state.mag_filter))
                    } else if state.mip_filter != MipFilterMode::None {
                        lod.and_then(|l| uniform_integer_lod(l, qm, state, max))
                            .map(|i| (i, state.min_filter))
                    } else {
                        None
                    };
                    if let Some((idx, filter)) = level {
                        if let Some(level) = levels.get(idx) {
                            if !level.is_srgb() {
                                if let Some(pixels) = array_layer_pixels(level, layer_i) {
                                    let (w, h) = (level.width, level.height);
                                    sample_u8_slice_4quads(
                                        pixels, w, h, state, filter, u, v, qm, out,
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            if sample_array_16_fast(levels, state, u, v, layer, lod, qm, out) {
                return;
            }
        }
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let us = u.0[q].to_f32s();
            let vs = v.0[q].to_f32s();
            let ls = layer.0[q].to_f32s();
            let lods = lod.map(|l| l.0[q].to_f32s());
            for lane in 0..4 {
                sample_array_lane_into(tex, state, &us, &vs, &ls, lods.as_ref(), out, q, lane);
            }
        }
    }

    /// `sampler3D` sampling with trilinear interpolation across `z`.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_3d_batch(slot, u, v, w, None, active, out);
        self.swizzle_depth_slot(slot, out);
    }

    /// `sampler3D` sampling at an explicit per-lane LOD.
    #[allow(clippy::too_many_arguments)]
    pub fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_3d_batch(slot, u, v, w, Some(lod), active, out);
        self.swizzle_depth_slot(slot, out);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sample_3d_batch(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: Option<&Lane16>,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            fill_missing(active, out);
            return;
        };
        if qm == 0 {
            return;
        }
        // An implicit-LOD 3D sample includes the r derivative scaled by the base depth, so
        // oblique slices minify by the full volume footprint.
        let implicit;
        let lod = match lod {
            Some(lod) => Some(lod),
            None => {
                let dims = tex
                    .level_window(0, state)
                    .and_then(|(levels, (w, h))| levels.first().map(|l| (w, h, l.depth.max(1))))
                    .unwrap_or((0, 0, 0));
                implicit = implicit_lod_volume(state, dims, u, v, Some(w), qm);
                Some(&implicit)
            }
        };
        if sample_3d_batch_fast(tex, state, u, v, w, lod, qm, out) {
            return;
        }
        sample_3d_batch_scalar(tex, state, u, v, w, lod, qm, out);
    }

    /// Exact `texelFetch` for a 2D array; out-of-range lanes read `[0, 0, 0, 0]`.
    #[allow(clippy::too_many_arguments)]
    pub fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            *out = [Lane16::zero(); 4];
            return;
        };
        let levels = tex.faces.first().filter(|l| !l.is_empty());
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = x.0[q].to_i32s();
            let ys = y.0[q].to_i32s();
            let ls = layer.0[q].to_i32s();
            let lods = lod.0[q].to_i32s();
            let lanes = core::array::from_fn(|l| {
                let level = levels.and_then(|levels| {
                    let idx = if lods[l] < 0 {
                        0
                    } else {
                        (lods[l] as usize).min(levels.len() - 1)
                    };
                    levels.get(idx)
                });
                let layer_idx = if ls[l] < 0 {
                    usize::MAX
                } else {
                    ls[l] as usize
                };
                let c = match level {
                    Some(level) => {
                        fetch_layer_texel(level, layer_idx, i64::from(xs[l]), i64::from(ys[l]))
                    }
                    None => [0.0; 4],
                };
                Lane4::from_f32s(c[0], c[1], c[2], c[3])
            });
            write_quad_into(out, q, Lane4::transpose4(lanes));
        }
        swizzle_depth_16(out, tex.depth_red_only(state));
    }

    /// Exact `texelFetch` for a 3D texture; out-of-range lanes read `[0, 0, 0, 0]`.
    #[allow(clippy::too_many_arguments)]
    pub fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        let Some((tex, state)) = self.get_slot(slot) else {
            *out = [Lane16::zero(); 4];
            return;
        };
        let levels = tex.faces.first().filter(|l| !l.is_empty());
        for q in 0..4 {
            if qm & (1 << q) == 0 {
                continue;
            }
            let xs = x.0[q].to_i32s();
            let ys = y.0[q].to_i32s();
            let zs = z.0[q].to_i32s();
            let lods = lod.0[q].to_i32s();
            let lanes = core::array::from_fn(|l| {
                let level = levels.and_then(|levels| {
                    let idx = if lods[l] < 0 {
                        0
                    } else {
                        (lods[l] as usize).min(levels.len() - 1)
                    };
                    levels.get(idx)
                });
                let c = match level {
                    Some(level) => {
                        fetch_3d_texel(level, i64::from(xs[l]), i64::from(ys[l]), i64::from(zs[l]))
                    }
                    None => [0.0; 4],
                };
                Lane4::from_f32s(c[0], c[1], c[2], c[3])
            });
            write_quad_into(out, q, Lane4::transpose4(lanes));
        }
        swizzle_depth_16(out, tex.depth_red_only(state));
    }

    /// Dimensions of the 3D texture bound to `slot` at mip `lod` from `TEXTURE_BASE_LEVEL`.
    pub fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        let Some((tex, _)) = self.get_slot(slot) else {
            return (1, 1, 1);
        };
        let Some(levels) = tex.faces.first().filter(|l| !l.is_empty()) else {
            return (1, 1, 1);
        };
        let base = tex.effective_base_level();
        let idx = base.saturating_add(lod.max(0) as usize);
        let idx = idx.min(levels.len() - 1);
        let Some(level) = levels.get(idx) else {
            return (1, 1, 1);
        };
        (level.width, level.height, level.depth.max(1))
    }
}

impl Default for BoundSamplers<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Delegating sampler that shifts every implicit 2D/cube LOD by [`SUPER_QUAD_LOD_BIAS`], so
/// the VM recovers the true screen-space level from 2-pixel-spaced super-quad lane centres.
/// Every explicit-LOD and unfiltered path forwards unchanged.
pub struct CoarseLodSampler<'a> {
    inner: &'a dyn TextureSampler,
}

impl<'a> CoarseLodSampler<'a> {
    pub fn new(inner: &'a dyn TextureSampler) -> Self {
        Self { inner }
    }
}

impl TextureSampler for CoarseLodSampler<'_> {
    fn any_mip_or_dual_filter(&self) -> bool {
        self.inner.any_mip_or_dual_filter()
    }

    fn has_vrs_incompatible_sampler(&self) -> bool {
        self.inner.has_vrs_incompatible_sampler()
    }

    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        self.inner.fast_2d_unit(sampler)
    }

    fn fast_shadow_unit(&self, sampler: u8) -> Option<crate::shader::ir::FastShadowUnit<'_>> {
        self.inner.fast_shadow_unit(sampler)
    }

    fn is_missing_2d(&self, sampler: u8) -> bool {
        self.inner.is_missing_2d(sampler)
    }

    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_16_biased(sampler, u, v, active, out, SUPER_QUAD_LOD_BIAS);
    }

    fn sample_2d_lod_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_2d_lod_16(sampler, u, v, lod, active, out);
    }

    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_cube_16_biased(sampler, x, y, z, active, out, SUPER_QUAD_LOD_BIAS);
    }

    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d(sampler, u, v)
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d_lod(sampler, u, v, lod)
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.inner.sample_cube(sampler, x, y, z)
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.texel_fetch_2d(sampler, x, y, lod)
    }

    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_16(sampler, x, y, lod, active, out);
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        self.inner.texture_size_2d(sampler, lod)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_cube_lod_16(slot, x, y, z, lod, active, out);
    }

    fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner.sample_2d_shadow_16(slot, u, v, ref_z, active)
    }

    fn sample_cube_shadow_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner
            .sample_cube_shadow_16(slot, x, y, z, ref_z, active)
    }

    fn sample_2d_array_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner
            .sample_2d_array_shadow_16(slot, u, v, layer, ref_z, active)
    }

    fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_16(slot, u, v, layer, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_lod_16(slot, u, v, layer, lod, active, out);
    }

    fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_16(slot, u, v, w, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_lod_16(slot, u, v, w, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_array_16(slot, x, y, layer, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_3d_16(slot, x, y, z, lod, active, out);
    }

    fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        self.inner.texture_size_3d(slot, lod)
    }
}

/// Delegating sampler that samples each tight 2x2 VRS quad with analytic screen-space UV
/// gradients for mipmap LOD instead of lane-neighbour finite differences.
pub struct Grad2DLodSampler<'a> {
    inner: &'a dyn TextureSampler,
    du_dx: &'a Lane16,
    du_dy: &'a Lane16,
    dv_dx: &'a Lane16,
    dv_dy: &'a Lane16,
}

impl<'a> Grad2DLodSampler<'a> {
    pub fn new(
        inner: &'a dyn TextureSampler,
        du_dx: &'a Lane16,
        du_dy: &'a Lane16,
        dv_dx: &'a Lane16,
        dv_dy: &'a Lane16,
    ) -> Self {
        Self {
            inner,
            du_dx,
            du_dy,
            dv_dx,
            dv_dy,
        }
    }
}

impl TextureSampler for Grad2DLodSampler<'_> {
    fn any_mip_or_dual_filter(&self) -> bool {
        self.inner.any_mip_or_dual_filter()
    }

    fn has_vrs_incompatible_sampler(&self) -> bool {
        self.inner.has_vrs_incompatible_sampler()
    }

    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        self.inner.fast_2d_unit(sampler)
    }

    fn fast_shadow_unit(&self, sampler: u8) -> Option<crate::shader::ir::FastShadowUnit<'_>> {
        self.inner.fast_shadow_unit(sampler)
    }

    fn is_missing_2d(&self, sampler: u8) -> bool {
        self.inner.is_missing_2d(sampler)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_2d_grad_16(
            sampler, u, v, self.du_dx, self.du_dy, self.dv_dx, self.dv_dy, active, out,
        );
    }

    fn sample_2d_lod_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_2d_lod_16(sampler, u, v, lod, active, out);
    }

    fn sample_cube_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_cube_16(sampler, x, y, z, active, out);
    }

    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d(sampler, u, v)
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d_lod(sampler, u, v, lod)
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.inner.sample_cube(sampler, x, y, z)
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.texel_fetch_2d(sampler, x, y, lod)
    }

    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_16(sampler, x, y, lod, active, out);
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        self.inner.texture_size_2d(sampler, lod)
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_cube_lod_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_cube_lod_16(slot, x, y, z, lod, active, out);
    }

    fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner.sample_2d_shadow_16(slot, u, v, ref_z, active)
    }

    fn sample_cube_shadow_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner
            .sample_cube_shadow_16(slot, x, y, z, ref_z, active)
    }

    fn sample_2d_array_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.inner
            .sample_2d_array_shadow_16(slot, u, v, layer, ref_z, active)
    }

    fn sample_2d_array_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_16(slot, u, v, layer, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_2d_array_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .sample_2d_array_lod_16(slot, u, v, layer, lod, active, out);
    }

    fn sample_3d_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_16(slot, u, v, w, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_3d_lod_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        w: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_3d_lod_16(slot, u, v, w, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_2d_array_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        layer: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_2d_array_16(slot, x, y, layer, lod, active, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn texel_fetch_3d_16(
        &self,
        slot: usize,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner
            .texel_fetch_3d_16(slot, x, y, z, lod, active, out);
    }

    fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        self.inner.texture_size_3d(slot, lod)
    }
}
