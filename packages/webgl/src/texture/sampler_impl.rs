// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::gale::{
    GALE_CUBE_FLAG_MIPMAPPED, GALE_CUBE_FLAG_VALID, GALE_CUBE_LEVEL_RGB565, GALE_LEVEL_RGB565_BIT,
    GALE_MAX_CUBE_LEVELS, GALE_MAX_MIP_LEVELS, GALE_TEX2D_FLAG_MIPMAPPED, GALE_TEX2D_FLAG_MIXED,
    GALE_TEX2D_FLAG_NEAREST, GALE_TEX2D_FLAG_RGB565, GALE_TEX2D_FLAG_U8, GALE_TEX2D_FLAG_X_REPEAT,
    GALE_TEX2D_FLAG_Y_FLIP, GALE_TEX2D_FLAG_Y_REPEAT, GaleCubeDesc, GaleCubeLevelDesc,
    GaleMipLevelDesc, GaleTex2DDesc,
};
use crate::shader::ir::FastShadowUnit;

/// Samples one level for every active quad with `filter`, mirroring `sample_2d_16_bound`'s
/// single-level dispatch across the POT, NPOT, packed, sRGB, F32, depth and F16 kernels.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_direct_level_4quads(
    level: &MipLevel,
    state: &SamplerState,
    filter: FilterMode,
    u: &Lane16,
    v: &Lane16,
    qm: u8,
    out: &mut [Lane16; 4],
) -> bool {
    if !level.is_srgb() {
        if let Some(pot) = pot_u8_linear(level, state) {
            let v_flipped;
            let v = if level.y_flipped() {
                v_flipped = Lane16::splat_f32(1.0).sub(*v);
                &v_flipped
            } else {
                v
            };
            match filter {
                FilterMode::Linear => sample_u8_linear_pot_4quads(
                    pot.pixels, pot.w, pot.h, pot.ws, pot.wt, u, v, qm, out,
                ),
                FilterMode::Nearest => sample_u8_nearest_pot_4quads(
                    pot.pixels, pot.w, pot.h, pot.ws, pot.wt, u, v, qm, out,
                ),
            }
            return true;
        }
        if let Some(npot) = npot_u8_linear(level, state) {
            match filter {
                FilterMode::Linear => sample_u8_linear_npot_4quads(
                    npot.pixels,
                    npot.w,
                    npot.h,
                    npot.ws,
                    npot.wt,
                    u,
                    v,
                    qm,
                    out,
                ),
                FilterMode::Nearest => sample_u8_nearest_npot_4quads(
                    npot.pixels,
                    npot.w,
                    npot.h,
                    npot.ws,
                    npot.wt,
                    u,
                    v,
                    qm,
                    out,
                ),
            }
            return true;
        }
        if let Some(packed) = packed_level(level, state.wrap_s, state.wrap_t) {
            packed.quads(filter, u, v, qm, out);
            return true;
        }
    } else if sample_srgb_u8_level_4quads(level, state, filter, u, v, qm, out) {
        return true;
    }
    sample_f32_level_4quads(level, state, filter, u, v, qm, out)
        || sample_depth_level_4quads(level, state, filter, u, v, qm, out)
        || sample_f16_level_4quads(level, state, filter, u, v, qm, out)
}

impl BoundSamplers<'_> {
    /// Body of [`TextureSampler::sample_2d_lod_16`] before the WebGL 2 depth swizzle.
    #[inline(never)]
    fn sample_2d_lod_16_raw(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        if qm == 0 {
            return;
        }
        let Some((tex, state)) = self.get(sampler) else {
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, opaque_black());
                }
            }
            return;
        };
        let cached = self.plan(sampler);
        let fallback = cached
            .is_none()
            .then(|| Sampler2DPlan::resolve(tex, state))
            .flatten();
        let Some(plan) = cached.or(fallback.as_ref()) else {
            // A quad whose lanes floor to different levels keeps the per-lane sampler.
            sample_2d_lod_16_quads(tex, state, u, v, lod, out, qm);
            return;
        };
        self.sample_2d_lod_16_resolved(tex, state, plan, qm, u, v, lod, out);
    }

    /// Resolved body of [`Self::sample_2d_lod_16_raw`] on a cached unit plan.
    #[allow(clippy::too_many_arguments)]
    fn sample_2d_lod_16_resolved(
        &self,
        tex: &Texture,
        state: &SamplerState,
        plan: &Sampler2DPlan<'_>,
        qm: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let levels = plan.levels;
        // A single-level F32/F16 texture (shadow map, HDR target) has one reachable level
        // for every LOD; with matching filters it takes the 16-wide float kernel.
        if levels.len() <= 1 && plan.min_mag_equal {
            if let Some(level) = levels.first() {
                if sample_f32_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                    || sample_depth_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                    || sample_f16_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                {
                    return;
                }
            }
        }
        // A mip chain keeps its base level's POT-ness, and a POT level never
        // resolves as NPOT (or the reverse), so the arm is picked once, not tried
        // twice: the failed arm used to redo the whole rho and level analysis.
        let srgb = plan.srgb;
        let pot = plan.pot;
        let sample = |qmask: u8, out: &mut [Lane16; 4]| -> bool {
            if srgb {
                sample_2d_lod_srgb_16(levels, state, u, v, lod, qmask, out)
            } else if pot {
                sample_2d_lod_pot_16(levels, state, u, v, lod, qmask, out)
            } else {
                sample_2d_lod_npot_16(levels, state, u, v, lod, qmask, out)
            }
        };
        if sample(qm, out) {
            return;
        }
        // Retry each active quad alone so one straddling quad only falls back for itself.
        let mut fallback_qm = qm;
        if (qm & (qm - 1)) != 0 {
            fallback_qm = 0;
            for q in 0..4 {
                let bit = 1u8 << q;
                if qm & bit == 0 {
                    continue;
                }
                if !sample(bit, out) {
                    fallback_qm |= bit;
                }
            }
        }
        if fallback_qm != 0 {
            sample_2d_lod_16_quads(tex, state, u, v, lod, out, fallback_qm);
        }
    }

    /// Body of [`TextureSampler::texel_fetch_2d_16`] before the WebGL 2 depth swizzle.
    #[inline(never)]
    fn texel_fetch_2d_16_raw(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        if qm == 0 {
            return;
        }
        let Some((tex, _)) = self.get(sampler) else {
            // An unbound slot keeps the per-lane opaque-black default for active quads.
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, opaque_black());
                }
            }
            return;
        };
        let zero_lod =
            (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].to_u32s().iter().all(|&v| v == 0));
        // `texelFetch` indexes the stored levels directly, so this mirrors
        // `Texture::texel_fetch_2d` and hoists level 0 for all 16 lanes.
        let levels = tex
            .faces
            .first()
            .filter(|l| !l.is_empty())
            .map(Vec::as_slice);
        if zero_lod {
            if let Some(level) = levels.and_then(|l| l.first()) {
                // `RGBA32F` storage is 16 B per texel: the same batched fetch with no
                // normalization, which is what the float levels need.
                if let TexelData::F32(data) = &level.data {
                    if !level.is_srgb() && !level.y_flipped() {
                        let w = level.width as usize;
                        let h = level.height as usize;
                        let count = w.saturating_mul(h);
                        if count != 0 {
                            if let Some(pixels) = data.as_chunks::<4>().0.get(..count) {
                                for q in 0..4 {
                                    if qm & (1 << q) == 0 {
                                        continue;
                                    }
                                    let color = texel_fetch_f32_quad(pixels, w, h, x.0[q], y.0[q]);
                                    write_quad_into(out, q, color);
                                }
                                return;
                            }
                        }
                    }
                }
            }
            texel_fetch_2d_16_other(tex, levels, x, y, lod, true, qm, out);
            return;
        }
        texel_fetch_2d_16_other(tex, levels, x, y, lod, false, qm, out);
    }
}

impl TextureSampler for BoundSamplers<'_> {
    fn has_vrs_incompatible_sampler(&self) -> bool {
        BoundSamplers::has_vrs_incompatible_sampler(self)
    }

    fn has_vrs_incompatible_sampler_allowing_nearest(&self) -> bool {
        BoundSamplers::has_vrs_incompatible_sampler_with(self, true)
    }

    #[inline(always)]
    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.sample_2d_16_at(sampler, u, v, active, out, 0.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_2d_grad_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        du_dx: &Lane16,
        du_dy: &Lane16,
        dv_dx: &Lane16,
        dv_dy: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        let qm = active_mask_clear(active, out);
        if qm == 0 {
            return;
        }
        let Some((tex, state)) = self.get(sampler) else {
            let black = opaque_black();
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, black);
                }
            }
            return;
        };
        let cached = self.plan(sampler);
        let fallback = cached
            .is_none()
            .then(|| Sampler2DPlan::resolve(tex, state))
            .flatten();
        let plan = cached.or(fallback.as_ref());
        if state.mip_filter == MipFilterMode::None && state.min_filter == state.mag_filter {
            match plan {
                Some(plan) => sample_2d_16_bound_plan(tex, state, plan, u, v, active, out),
                None => fill_missing(active, out),
            }
            swizzle_depth_16(out, tex.depth_red_only(state));
            return;
        }
        let (w, h) = plan.map_or((0, 0), |plan| plan.dims);
        if w == 0 || h == 0 {
            let black = opaque_black();
            for q in 0..4 {
                if qm & (1 << q) != 0 {
                    write_quad_into(out, q, black);
                }
            }
            return;
        }
        let zero = Lane4::zero();
        let wf = Lane4::splat_f32(w as f32);
        let hf = Lane4::splat_f32(h as f32);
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
        let mut magnified = true;
        let mut rho_sq = [zero; 4];
        for (q, slot) in rho_sq.iter_mut().enumerate() {
            if qm & (1 << q) == 0 {
                continue;
            }
            let ux = du_dx.0[q].mul(wf);
            let vx = dv_dx.0[q].mul(hf);
            let uy = du_dy.0[q].mul(wf);
            let vy = dv_dy.0[q].mul(hf);
            let r = ux.mul(ux).add(vx.mul(vx)).max(uy.mul(uy).add(vy.mul(vy)));
            let valid = r.sub(r).eq(zero).and(r.ge(zero));
            let r = Lane4::select(valid, r, zero);
            magnified &= r.le(level0_rho_sq).mask_all();
            *slot = r;
        }
        if state.base_level == 0 && state.min_lod <= 0.0 && magnified {
            match plan {
                Some(plan) => {
                    self.sample_2d_lod_16_resolved(tex, state, plan, qm, u, v, &Lane16::zero(), out)
                }
                None => sample_2d_lod_16_quads(tex, state, u, v, &Lane16::zero(), out, qm),
            }
            swizzle_depth_16(out, tex.depth_red_only(state));
            return;
        }
        if let Some(plan) = plan {
            let levels = plan.levels;
            let max = levels.len().saturating_sub(1);
            if let Some(exp_offset) = nearest_mip_exp_offset(state, max) {
                let mut lvls = [[0u8; 4]; 4];
                for q in 0..4 {
                    if qm & (1 << q) != 0 {
                        lvls[q] = nearest_mip_levels_lane4(rho_sq[q], exp_offset, max);
                    }
                }
                let first = (qm.trailing_zeros() as usize) & 3;
                let lvl0 = lvls[first][0];
                let uniform =
                    (0..4).all(|q| qm & (1 << q) == 0 || lvls[q].iter().all(|&l| l == lvl0));
                let mut fallback_qm = qm;
                if uniform {
                    if let Some(level) = levels.get(lvl0 as usize) {
                        if sample_direct_level_4quads(level, state, state.min_filter, u, v, qm, out)
                        {
                            swizzle_depth_16(out, tex.depth_red_only(state));
                            return;
                        }
                    }
                } else {
                    for (q, &l) in lvls.iter().enumerate() {
                        let bit = 1u8 << q;
                        if qm & bit == 0 {
                            continue;
                        }
                        if l[0] != l[1] || l[0] != l[2] || l[0] != l[3] {
                            continue;
                        }
                        let Some(level) = levels.get(l[0] as usize) else {
                            continue;
                        };
                        if sample_direct_level_4quads(
                            level,
                            state,
                            state.min_filter,
                            u,
                            v,
                            bit,
                            out,
                        ) {
                            fallback_qm &= !bit;
                        }
                    }
                    if fallback_qm == 0 {
                        swizzle_depth_16(out, tex.depth_red_only(state));
                        return;
                    }
                }
                let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
                let half = Lane4::splat_f32(0.5);
                let bias = Lane4::splat_f32(state.lod_bias);
                let mut lod = [Lane4::zero(); 4];
                for (q, slot) in lod.iter_mut().enumerate() {
                    if fallback_qm & (1 << q) != 0 {
                        *slot = rho_sq[q].max(min_pos).log2_pos_fast().mul(half).add(bias);
                    }
                }
                let lod = Lane16(lod);
                sample_2d_lod_16_quads(tex, state, u, v, &lod, out, fallback_qm);
                swizzle_depth_16(out, tex.depth_red_only(state));
                return;
            }
        }
        let min_pos = Lane4::splat_f32(f32::MIN_POSITIVE);
        let half = Lane4::splat_f32(0.5);
        let bias = Lane4::splat_f32(state.lod_bias);
        for (q, slot) in rho_sq.iter_mut().enumerate() {
            if qm & (1 << q) != 0 {
                *slot = slot.max(min_pos).log2_pos_fast().mul(half).add(bias);
            }
        }
        let lod = Lane16(rho_sq);
        match plan {
            Some(plan) => self.sample_2d_lod_16_resolved(tex, state, plan, qm, u, v, &lod, out),
            None => sample_2d_lod_16_quads(tex, state, u, v, &lod, out, qm),
        }
        swizzle_depth_16(out, tex.depth_red_only(state));
    }

    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        let (tex, state) = self.get(sampler)?;
        resolve_fast_2d(tex, state)
    }

    fn gale_tex2d_desc(&self, sampler: u8) -> Option<GaleTex2DDesc> {
        let (tex, state) = self.get(sampler)?;
        let linear =
            state.min_filter == FilterMode::Linear && state.mag_filter == FilterMode::Linear;
        let nearest =
            state.min_filter == FilterMode::Nearest && state.mag_filter == FilterMode::Nearest;
        let supported = tex.target == TextureTarget::Tex2D
            && (linear || nearest)
            && matches!(
                state.mip_filter,
                MipFilterMode::None | MipFilterMode::Nearest
            )
            && state.lod_bias == 0.0
            && state.min_lod <= 0.0
            && state.max_lod >= 11.0
            && matches!(state.wrap_s, WrapMode::Repeat | WrapMode::ClampToEdge)
            && matches!(state.wrap_t, WrapMode::Repeat | WrapMode::ClampToEdge);
        if !supported {
            return None;
        }
        let (levels, (base_w, base_h)) = tex.level_window(0, state)?;
        if base_w == 0 || base_h == 0 || !base_w.is_power_of_two() || !base_h.is_power_of_two() {
            return None;
        }
        let y_flipped = levels.first()?.y_flipped();
        let mipmapped = state.mip_filter == MipFilterMode::Nearest && levels.len() > 1;
        let count = if mipmapped {
            levels.len().min(GALE_MAX_MIP_LEVELS)
        } else {
            1
        };
        let mut flags = 0u32;
        if nearest {
            flags |= GALE_TEX2D_FLAG_NEAREST;
        }
        if y_flipped {
            flags |= GALE_TEX2D_FLAG_Y_FLIP;
        }
        if state.wrap_s == WrapMode::Repeat {
            flags |= GALE_TEX2D_FLAG_X_REPEAT;
        }
        if state.wrap_t == WrapMode::Repeat {
            flags |= GALE_TEX2D_FLAG_Y_REPEAT;
        }
        if mipmapped {
            flags |= GALE_TEX2D_FLAG_MIPMAPPED;
        }
        let mut desc = GaleTex2DDesc {
            base_w: base_w as f32,
            base_h: base_h as f32,
            max_level: (count - 1) as u32,
            flags,
            ..GaleTex2DDesc::default()
        };
        let mut fmt_flag: Option<u32> = None;
        for (level, slot) in levels.iter().take(count).zip(desc.levels.iter_mut()) {
            if level.is_srgb()
                || level.y_flipped() != y_flipped
                || level.format.is_u8_integer()
                || !level.width.is_power_of_two()
                || !level.height.is_power_of_two()
            {
                return None;
            }
            let texels = (level.width as usize).checked_mul(level.height as usize)?;
            let (pixels_ptr, flag, type_bit) = match &level.data {
                TexelData::U8(bytes) => {
                    if bytes.len() < texels.checked_mul(4)? {
                        return None;
                    }
                    (bytes.as_ptr() as usize as u32, GALE_TEX2D_FLAG_U8, 0)
                }
                TexelData::Rgb565(words) => {
                    if words.len() < texels {
                        return None;
                    }
                    (
                        words.as_ptr() as usize as u32,
                        GALE_TEX2D_FLAG_RGB565,
                        GALE_LEVEL_RGB565_BIT,
                    )
                }
                _ => return None,
            };
            // A chain mixing U8 and RGB565 levels stays inline and selects per level via
            // its high `w_shift` bit; only the homogeneous flags describe the whole chain.
            fmt_flag = Some(match fmt_flag {
                None => flag,
                Some(prev) if prev == flag => prev,
                Some(_) => GALE_TEX2D_FLAG_MIXED,
            });
            *slot = GaleMipLevelDesc {
                pixels_ptr,
                w_mask: (level.width - 1) as i32,
                h_mask: (level.height - 1) as i32,
                w_shift: level.width.trailing_zeros() | type_bit,
            };
        }
        desc.flags |= fmt_flag.unwrap_or(GALE_TEX2D_FLAG_U8);
        Some(desc)
    }

    fn gale_cube_desc(&self, sampler: u8) -> Option<GaleCubeDesc> {
        let (tex, state) = self.get(sampler)?;
        let supported = tex.target == TextureTarget::CubeMap
            && state.min_filter == FilterMode::Linear
            && state.mag_filter == FilterMode::Linear
            && matches!(
                state.mip_filter,
                MipFilterMode::None | MipFilterMode::Nearest
            )
            && state.lod_bias == 0.0
            && state.min_lod <= 0.0;
        if !supported || tex.faces.len() < 6 {
            return None;
        }
        let n_levels = tex.faces[0].len();
        if n_levels == 0 || tex.faces.iter().take(6).any(|f| f.len() != n_levels) {
            return None;
        }
        let (base, max) = state.level_range(n_levels);
        let mipmapped = state.mip_filter == MipFilterMode::Nearest && max > base;
        let count = if mipmapped {
            (max - base + 1).min(GALE_MAX_CUBE_LEVELS)
        } else {
            1
        };
        let base_size = tex.faces.first()?.get(base)?.width;
        if base_size == 0 {
            return None;
        }
        let mut desc = GaleCubeDesc {
            base_size: base_size as f32,
            max_level: (count - 1) as u32,
            flags: GALE_CUBE_FLAG_VALID
                | if mipmapped {
                    GALE_CUBE_FLAG_MIPMAPPED
                } else {
                    0
                },
            ..GaleCubeDesc::default()
        };
        for (face, slots) in desc.faces.iter_mut().enumerate() {
            for (lvl, slot) in slots.iter_mut().take(count).enumerate() {
                let level = tex.faces.get(face)?.get(base + lvl)?;
                let size = level.width as usize;
                if level.y_flipped() || level.width != level.height {
                    return None;
                }
                let stride = size.checked_add(2)?;
                let padded = stride.checked_mul(stride)?;
                let (ptr, flags) = match tex.cube_border(face, base + lvl)? {
                    CubeBorder::U8(bytes) if bytes.len() >= padded => {
                        (bytes.as_ptr() as usize as u32, 0)
                    }
                    CubeBorder::Rgb565(words) if words.len() >= padded => {
                        (words.as_ptr() as usize as u32, GALE_CUBE_LEVEL_RGB565)
                    }
                    _ => return None,
                };
                *slot = GaleCubeLevelDesc {
                    ptr,
                    size: size as i32,
                    stride: stride as i32,
                    flags,
                };
            }
        }
        Some(desc)
    }

    fn fast_shadow_unit(&self, sampler: u8) -> Option<FastShadowUnit<'_>> {
        let (tex, state) = self.get(sampler)?;
        resolve_fast_shadow(tex, state)
    }

    fn separable_2d_level(&self, sampler: u8) -> Option<(&MipLevel, &SamplerState)> {
        let (tex, state) = self.get(sampler)?;
        if tex.target != TextureTarget::Tex2D || state.base_level != 0 {
            return None;
        }
        if state.mip_filter != MipFilterMode::None && tex.mip_count() > 1 {
            return None;
        }
        Some((tex.level_ref(0, 0)?, state))
    }

    fn is_missing_2d(&self, sampler: u8) -> bool {
        match self.get(sampler) {
            None => true,
            Some((tex, state)) => {
                tex.target != TextureTarget::Tex2D || tex.level_window(0, state).is_none()
            }
        }
    }

    fn sample_2d_16_biased(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        self.sample_2d_16_at(sampler, u, v, active, out, bias);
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
        self.sample_2d_lod_16_raw(sampler, u, v, lod, active, out);
        self.swizzle_depth_unit(sampler, out);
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
        self.sample_cube_16_at(sampler, x, y, z, active, out, 0.0);
    }

    fn sample_cube_16_biased(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        z: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
        bias: f32,
    ) {
        self.sample_cube_16_at(sampler, x, y, z, active, out, bias);
    }

    fn any_mip_or_dual_filter(&self) -> bool {
        BoundSamplers::any_mip_or_dual_filter(self)
    }

    #[inline(always)]
    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_2d(state, u, v),
            None => opaque_black(),
        }
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_2d_lod(state, u, v, lod),
            None => opaque_black(),
        }
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => tex.sample_cube(state, x, y, z),
            None => opaque_black(),
        }
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        match self.get(sampler) {
            Some((tex, state)) => {
                let mut color = tex.texel_fetch_2d(x, y, lod);
                swizzle_depth_lanes(&mut color, tex.depth_red_only(state));
                color
            }
            None => opaque_black(),
        }
    }

    /// Batches the unfiltered fetch: a uniform `lod == 0` on RGBA8 hoists level 0 once for
    /// all 16 lanes, and out-of-range texels read `[0, 0, 0, 0]` per ES 3.0 §8.9.2.
    #[inline(never)]
    fn texel_fetch_2d_16(
        &self,
        sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.texel_fetch_2d_16_raw(sampler, x, y, lod, active, out);
        self.swizzle_depth_unit(sampler, out);
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        match self.get(sampler) {
            Some((tex, _)) => tex.size_at_lod(lod),
            None => (1.0, 1.0),
        }
    }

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
        BoundSamplers::sample_cube_lod_16(self, slot, x, y, z, lod, active, out);
    }

    fn sample_2d_shadow_16(
        &self,
        slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        BoundSamplers::sample_2d_shadow_16(self, slot, u, v, ref_z, active)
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
        BoundSamplers::sample_cube_shadow_16(self, slot, x, y, z, ref_z, active)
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
        BoundSamplers::sample_2d_array_shadow_16(self, slot, u, v, layer, ref_z, active)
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
        BoundSamplers::sample_2d_array_16(self, slot, u, v, layer, active, out);
    }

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
        BoundSamplers::sample_2d_array_lod_16(self, slot, u, v, layer, lod, active, out);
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
        BoundSamplers::sample_3d_16(self, slot, u, v, w, active, out);
    }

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
        BoundSamplers::sample_3d_lod_16(self, slot, u, v, w, lod, active, out);
    }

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
        BoundSamplers::texel_fetch_2d_array_16(self, slot, x, y, layer, lod, active, out);
    }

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
        BoundSamplers::texel_fetch_3d_16(self, slot, x, y, z, lod, active, out);
    }

    fn texture_size_3d(&self, slot: usize, lod: i32) -> (u32, u32, u32) {
        BoundSamplers::texture_size_3d(self, slot, lod)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth_texture(format_gl: u32, format: TexFormat, depth: f32) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.faces[0].push(MipLevel {
            width: 1,
            height: 1,
            depth: 1,
            format,
            gl_internal_format: format_gl,
            gl_type: 0x1406,
            data: TexelData::Depth(vec![depth]),
            y_flipped: false,
        });
        tex
    }

    fn nearest_state(depth_red_only: bool) -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            mip_filter: MipFilterMode::None,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            depth_red_only,
            ..SamplerState::default()
        }
    }

    fn assert_depth_channels(got: [f32; 4], depth: f32, red_only: bool, label: &str) {
        let gb = if red_only { 0.0 } else { depth };
        let want = [depth, gb, gb, 1.0];
        for (c, (&g, &w)) in got.iter().zip(&want).enumerate() {
            assert_eq!(g.to_bits(), w.to_bits(), "{label} c{c}: got {g} want {w}");
        }
    }

    fn assert_depth_batch(out: &[Lane16; 4], depth: f32, red_only: bool, label: &str) {
        assert_depth_channels(
            [
                out[0].0[0].to_f32s()[0],
                out[1].0[0].to_f32s()[0],
                out[2].0[0].to_f32s()[0],
                out[3].0[0].to_f32s()[0],
            ],
            depth,
            red_only,
            label,
        );
    }

    fn assert_depth_lanes(out: &[Lane4; 4], depth: f32, red_only: bool, label: &str) {
        assert_depth_channels(
            [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ],
            depth,
            red_only,
            label,
        );
    }

    /// WebGL 2 samples every depth format as `(D, 0, 0, 1)`, while WebGL 1 keeps the
    /// `WEBGL_depth_texture` `(D, D, D, 1)` expansion across every non-shadow path.
    #[test]
    fn webgl2_depth_samples_zero_green_and_blue_while_webgl1_repeats_depth() {
        let formats = [
            (0x81A5u32, TexFormat::Depth32F),
            (0x81A6, TexFormat::Depth32F),
            (0x8CAC, TexFormat::Depth32F),
            (0x88F0, TexFormat::Depth24Stencil8),
            (0x8CAD, TexFormat::Depth24Stencil8),
        ];
        let half4 = Lane4::splat_f32(0.5);
        let zero4 = Lane4::zero();
        let half16 = Lane16::splat_f32(0.5);
        let zero16 = Lane16::zero();
        let active = Lane16::all_ones();
        for (format_gl, format) in formats {
            for red_only in [false, true] {
                let tex = depth_texture(format_gl, format, 0.25);
                let state = nearest_state(red_only);
                let label = format!("{format_gl:#x} red_only={red_only}");

                let sample_2d = tex.sample_2d(&state, half4, half4);
                assert_depth_lanes(&sample_2d, 0.25, red_only, &format!("{label} sample_2d"));
                let sample_lod = tex.sample_2d_lod(&state, half4, half4, zero4);
                assert_depth_lanes(
                    &sample_lod,
                    0.25,
                    red_only,
                    &format!("{label} sample_2d_lod"),
                );

                let mut bound = BoundSamplers::new();
                assert!(bound.bind(0, &tex, state));

                let mut out = [Lane16::zero(); 4];
                bound.sample_2d_16(0, &half16, &half16, &active, &mut out);
                assert_depth_batch(&out, 0.25, red_only, &format!("{label} sample_2d_16"));
                let mut out = [Lane16::zero(); 4];
                bound.sample_2d_lod_16(0, &half16, &half16, &zero16, &active, &mut out);
                assert_depth_batch(&out, 0.25, red_only, &format!("{label} sample_2d_lod_16"));

                let fetched = bound.texel_fetch_2d(0, zero4, zero4, zero4);
                assert_depth_lanes(&fetched, 0.25, red_only, &format!("{label} texel_fetch_2d"));
                let mut out = [Lane16::zero(); 4];
                bound.texel_fetch_2d_16(0, &zero16, &zero16, &zero16, &active, &mut out);
                assert_depth_batch(&out, 0.25, red_only, &format!("{label} texel_fetch_2d_16"));
            }
        }
    }

    /// Cube and 2D-array depth sampling applies the same WebGL 2 red-only swizzle.
    #[test]
    fn webgl2_depth_swizzle_covers_cube_and_array_samplers() {
        let mut cube = Texture::new(TextureTarget::CubeMap);
        for face in 0..6 {
            cube.upload_depth_f32(face, 0, 1, 1, &[0.25])
                .expect("cube depth upload");
            cube.set_level_gl_format(face, 0, 0x8CAC, 0x1406);
        }
        let mut array = Texture::new(TextureTarget::Tex2DArray);
        array.faces[0].push(MipLevel {
            width: 1,
            height: 1,
            depth: 2,
            format: TexFormat::Depth32F,
            gl_internal_format: 0x8CAC,
            gl_type: 0x1406,
            data: TexelData::Depth(vec![0.25, 0.5]),
            y_flipped: false,
        });
        let x = Lane16::splat_f32(0.5);
        let y = Lane16::splat_f32(0.0);
        let z = Lane16::splat_f32(0.0);
        let u = Lane16::splat_f32(0.5);
        let v = Lane16::splat_f32(0.5);
        let layer0 = Lane16::splat_f32(0.0);
        let zero16 = Lane16::zero();
        let active = Lane16::all_ones();
        for red_only in [false, true] {
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &cube, nearest_state(red_only)));
            let mut out = [Lane16::zero(); 4];
            bound.sample_cube_16(0, &x, &y, &z, &active, &mut out);
            assert_depth_batch(&out, 0.25, red_only, &format!("cube red_only={red_only}"));
            let mut out = [Lane16::zero(); 4];
            bound.sample_cube_lod_16(0, &x, &y, &z, &zero16, &active, &mut out);
            assert_depth_batch(
                &out,
                0.25,
                red_only,
                &format!("cube lod red_only={red_only}"),
            );

            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &array, nearest_state(red_only)));
            let mut out = [Lane16::zero(); 4];
            bound.sample_2d_array_16(0, &u, &v, &layer0, &active, &mut out);
            assert_depth_batch(&out, 0.25, red_only, &format!("array red_only={red_only}"));
            let mut out = [Lane16::zero(); 4];
            bound.sample_2d_array_lod_16(0, &u, &v, &layer0, &zero16, &active, &mut out);
            assert_depth_batch(
                &out,
                0.25,
                red_only,
                &format!("array lod red_only={red_only}"),
            );
            let mut out = [Lane16::zero(); 4];
            bound.texel_fetch_2d_array_16(0, &zero16, &zero16, &layer0, &zero16, &active, &mut out);
            assert_depth_batch(
                &out,
                0.25,
                red_only,
                &format!("array fetch red_only={red_only}"),
            );
        }
    }

    /// Negative control: non-depth textures keep all channels even with `depth_red_only`.
    #[test]
    fn depth_swizzle_leaves_color_textures_untouched() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_rgba32f(0, 0, 1, 1, &[0.25, 0.5, 0.75, 1.0])
            .expect("rgba32f upload");
        let state = nearest_state(true);
        let half = Lane4::splat_f32(0.5);
        let out = tex.sample_2d(&state, half, half);
        assert_eq!(
            [
                out[0].to_f32s()[0],
                out[1].to_f32s()[0],
                out[2].to_f32s()[0],
                out[3].to_f32s()[0],
            ]
            .map(f32::to_bits),
            [0.25f32, 0.5, 0.75, 1.0].map(f32::to_bits)
        );
    }

    fn gale_2d_texture(levels: &[(u32, u32, bool)], rgb565: bool) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        for &(w, h, flipped) in levels {
            let count = (w as usize) * (h as usize);
            let data = if rgb565 {
                TexelData::Rgb565(vec![0x7C1F; count])
            } else {
                TexelData::U8(vec![0x80; count * 4])
            };
            let format = if rgb565 {
                TexFormat::Rgb8
            } else {
                TexFormat::Rgba8
            };
            let mut level = MipLevel::new(w, h, 1, format, data);
            level.set_y_flipped(flipped);
            tex.faces[0].push(level);
        }
        tex
    }

    fn gale_state(
        min_filter: FilterMode,
        mip_filter: MipFilterMode,
        mag_filter: FilterMode,
        wrap_s: WrapMode,
        wrap_t: WrapMode,
    ) -> SamplerState {
        SamplerState {
            min_filter,
            mip_filter,
            mag_filter,
            wrap_s,
            wrap_t,
            ..SamplerState::default()
        }
    }

    fn gale_desc(tex: &Texture, state: SamplerState) -> Option<GaleTex2DDesc> {
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, tex, state));
        bound.gale_tex2d_desc(0)
    }

    /// Nearest and linear POT U8/RGB565 units describe inline across wraps and mip chains.
    #[test]
    fn gale_tex2d_desc_accepts_nearest_linear_u8_and_rgb565() {
        let wraps = [
            (WrapMode::Repeat, WrapMode::Repeat),
            (WrapMode::ClampToEdge, WrapMode::ClampToEdge),
            (WrapMode::Repeat, WrapMode::ClampToEdge),
            (WrapMode::ClampToEdge, WrapMode::Repeat),
        ];
        for rgb565 in [false, true] {
            let fmt_flags = if rgb565 {
                GALE_TEX2D_FLAG_RGB565
            } else {
                GALE_TEX2D_FLAG_U8
            };
            let type_bit = if rgb565 { GALE_LEVEL_RGB565_BIT } else { 0 };
            for (wrap_s, wrap_t) in wraps {
                let wrap_flags = u32::from(wrap_s == WrapMode::Repeat) * GALE_TEX2D_FLAG_X_REPEAT
                    + u32::from(wrap_t == WrapMode::Repeat) * GALE_TEX2D_FLAG_Y_REPEAT;
                for (min, mip) in [
                    (FilterMode::Nearest, MipFilterMode::None),
                    (FilterMode::Nearest, MipFilterMode::Nearest),
                    (FilterMode::Linear, MipFilterMode::None),
                    (FilterMode::Linear, MipFilterMode::Nearest),
                ] {
                    let tex = gale_2d_texture(&[(16, 16, false)], rgb565);
                    let state = gale_state(min, mip, min, wrap_s, wrap_t);
                    let desc = gale_desc(&tex, state).expect("POT level describes inline");
                    let nearest = u32::from(min == FilterMode::Nearest) * GALE_TEX2D_FLAG_NEAREST;
                    let want = fmt_flags | wrap_flags | nearest;
                    assert_eq!(
                        desc.flags, want,
                        "single rgb565={rgb565} min={min:?} wrap=({wrap_s:?},{wrap_t:?})"
                    );
                    assert_eq!((desc.base_w, desc.base_h), (16.0, 16.0));
                    assert_eq!(desc.max_level, 0);
                    assert_eq!(desc.levels[0].w_mask, 15);
                    assert_eq!(desc.levels[0].h_mask, 15);
                    assert_eq!(desc.levels[0].w_shift, 4 | type_bit);
                }
                for min in [FilterMode::Nearest, FilterMode::Linear] {
                    let levels = [(16, 16, false), (8, 8, false), (4, 4, false)];
                    let tex = gale_2d_texture(&levels, rgb565);
                    let state = gale_state(min, MipFilterMode::Nearest, min, wrap_s, wrap_t);
                    let desc = gale_desc(&tex, state).expect("POT mip chain describes inline");
                    let nearest = u32::from(min == FilterMode::Nearest) * GALE_TEX2D_FLAG_NEAREST;
                    let want = fmt_flags | wrap_flags | nearest | GALE_TEX2D_FLAG_MIPMAPPED;
                    assert_eq!(
                        desc.flags, want,
                        "mip rgb565={rgb565} min={min:?} wrap=({wrap_s:?},{wrap_t:?})"
                    );
                    assert_eq!(desc.max_level, 2);
                    assert_eq!(desc.levels[1].w_mask, 7);
                    assert_eq!(desc.levels[1].h_mask, 7);
                    assert_eq!(desc.levels[2].w_shift, 2 | type_bit);
                }
            }
        }
    }

    /// `GL_NEAREST` and `GL_NEAREST_MIPMAP_NEAREST` enter the inline nearest path.
    #[test]
    fn gale_tex2d_desc_accepts_gl_nearest_enum_filters() {
        let tex = gale_2d_texture(&[(16, 16, false), (8, 8, false)], false);
        let mut state = SamplerState::default();
        assert!(state.set_min_gl(0x2600));
        assert!(state.set_mag_gl(0x2600));
        let desc = gale_desc(&tex, state).expect("GL_NEAREST inlines");
        assert_ne!(desc.flags & GALE_TEX2D_FLAG_NEAREST, 0);
        assert_eq!(desc.max_level, 0);
        assert!(state.set_min_gl(0x2700));
        let desc = gale_desc(&tex, state).expect("GL_NEAREST_MIPMAP_NEAREST inlines");
        assert_ne!(desc.flags & GALE_TEX2D_FLAG_NEAREST, 0);
        assert_ne!(desc.flags & GALE_TEX2D_FLAG_MIPMAPPED, 0);
        assert_eq!(desc.max_level, 1);
    }

    /// Mixed filters, linear mip blending, mirror wrap, NPOT, sRGB and integer all fall back.
    #[test]
    fn gale_tex2d_desc_rejects_unsupported_sampler_states() {
        let tex = gale_2d_texture(&[(16, 16, false)], false);
        let nearest = gale_state(
            FilterMode::Nearest,
            MipFilterMode::None,
            FilterMode::Nearest,
            WrapMode::Repeat,
            WrapMode::Repeat,
        );
        assert!(gale_desc(&tex, nearest).is_some());
        let mixed_mag = SamplerState {
            mag_filter: FilterMode::Linear,
            ..nearest
        };
        assert!(gale_desc(&tex, mixed_mag).is_none());
        let mixed_mip = SamplerState {
            mip_filter: MipFilterMode::Linear,
            ..nearest
        };
        assert!(gale_desc(&tex, mixed_mip).is_none());
        let mirror = SamplerState {
            wrap_s: WrapMode::MirroredRepeat,
            ..nearest
        };
        assert!(gale_desc(&tex, mirror).is_none());
        let npot = gale_2d_texture(&[(12, 16, false)], false);
        assert!(gale_desc(&npot, nearest).is_none());
        let mut srgb = gale_2d_texture(&[(16, 16, false)], false);
        srgb.faces[0][0].format = TexFormat::Srgb8Alpha8;
        assert!(gale_desc(&srgb, nearest).is_none());
        let mut integer = gale_2d_texture(&[(16, 16, false)], false);
        integer.faces[0][0].format = TexFormat::Rgba8Ui;
        assert!(gale_desc(&integer, nearest).is_none());
    }

    /// Uniformly top-down chains set `Y_FLIP`; mixed orientations fall back.
    #[test]
    fn gale_tex2d_desc_sets_y_flip_when_all_described_levels_agree() {
        for rgb565 in [false, true] {
            let fmt_flags = if rgb565 {
                GALE_TEX2D_FLAG_RGB565
            } else {
                GALE_TEX2D_FLAG_U8
            };
            for min in [FilterMode::Nearest, FilterMode::Linear] {
                let nearest = u32::from(min == FilterMode::Nearest) * GALE_TEX2D_FLAG_NEAREST;
                let chain = [(16, 16, true), (8, 8, true), (4, 4, true)];
                let tex = gale_2d_texture(&chain, rgb565);
                let state = gale_state(
                    min,
                    MipFilterMode::Nearest,
                    min,
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                );
                let desc = gale_desc(&tex, state).expect("uniform top-down chain inlines");
                let want = fmt_flags
                    | nearest
                    | GALE_TEX2D_FLAG_Y_FLIP
                    | GALE_TEX2D_FLAG_MIPMAPPED
                    | GALE_TEX2D_FLAG_X_REPEAT;
                assert_eq!(desc.flags, want, "flipped rgb565={rgb565} min={min:?}");
                assert_eq!(desc.max_level, 2);

                let single = gale_2d_texture(&[(16, 16, true)], rgb565);
                let one_state = gale_state(
                    min,
                    MipFilterMode::None,
                    min,
                    WrapMode::Repeat,
                    WrapMode::ClampToEdge,
                );
                let desc = gale_desc(&single, one_state).expect("single top-down level inlines");
                assert_ne!(desc.flags & GALE_TEX2D_FLAG_Y_FLIP, 0);
                assert_eq!(desc.max_level, 0);

                let mixed = gale_2d_texture(&[(16, 16, true), (8, 8, false)], rgb565);
                assert!(
                    gale_desc(&mixed, state).is_none(),
                    "mixed orientation falls back rgb565={rgb565} min={min:?}"
                );
                // A non-mipmapped window describes only the base level's orientation.
                let base = gale_desc(&mixed, one_state).expect("base-only window inlines");
                assert_ne!(base.flags & GALE_TEX2D_FLAG_Y_FLIP, 0);
                assert_eq!(base.max_level, 0);
            }
        }
    }

    /// `vrs_nearest` accepts `NEAREST` filters while compare and integer units still reject.
    #[test]
    fn vrs_nearest_allowance_keeps_compare_and_integer_samplers_rejected() {
        let mut bound = BoundSamplers::new();
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            2,
            2,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&[10u8; 16]),
            UnpackParams::default(),
        )
        .expect("rgba8 upload");
        let linear = SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let nearest = SamplerState {
            min_filter: FilterMode::Nearest,
            mag_filter: FilterMode::Nearest,
            ..linear
        };
        assert!(bound.bind(0, &tex, nearest));
        assert!(bound.has_vrs_incompatible_sampler());
        assert!(
            !bound.has_vrs_incompatible_sampler_with(true),
            "NEAREST filters are allowed when vrs_nearest is on"
        );
        let compare = SamplerState {
            compare_mode: 1,
            ..nearest
        };
        assert!(bound.bind(0, &tex, compare));
        assert!(bound.has_vrs_incompatible_sampler_with(true));
        let mut integer = Texture::new(TextureTarget::Tex2D);
        integer.upload_integer_2d(0, 0, 2, 2, TexFormat::R8I, &[1.0; 4]);
        assert!(bound.bind(0, &integer, nearest));
        assert!(bound.has_vrs_incompatible_sampler_with(true));
    }
}
