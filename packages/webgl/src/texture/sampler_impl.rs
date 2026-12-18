// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::ir::FastShadowUnit;

impl TextureSampler for BoundSamplers<'_> {
    fn has_vrs_incompatible_sampler(&self) -> bool {
        BoundSamplers::has_vrs_incompatible_sampler(self)
    }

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

    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        let (tex, state) = self.get(sampler)?;
        resolve_fast_2d(tex, state)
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
        if let Some((levels, _)) = tex.level_window(0, state) {
            // A single-level F32/F16 texture (shadow map, HDR target) has one reachable level
            // for every LOD; with matching filters it takes the 16-wide float kernel.
            if levels.len() <= 1 && state.min_filter == state.mag_filter {
                if let Some(level) = levels.first() {
                    if sample_f32_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                        || sample_depth_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                        || sample_f16_level_4quads(level, state, state.mag_filter, u, v, qm, out)
                    {
                        return;
                    }
                }
            }
            if !levels.iter().any(|l| l.is_srgb()) {
                // A mip chain keeps its base level's POT-ness, and a POT level never
                // resolves as NPOT (or the reverse), so the arm is picked once, not tried
                // twice: the failed arm used to redo the whole rho and level analysis.
                let pot = levels
                    .first()
                    .is_some_and(|l| l.width.is_power_of_two() && l.height.is_power_of_two());
                let sampled = if pot {
                    sample_2d_lod_pot_16(levels, state, u, v, lod, qm, out)
                } else {
                    sample_2d_lod_npot_16(levels, state, u, v, lod, qm, out)
                };
                if sampled {
                    return;
                }
            } else if sample_2d_lod_srgb_16(levels, state, u, v, lod, qm, out) {
                return;
            }
        }
        // A quad whose lanes floor to different levels keeps the per-lane sampler.
        sample_2d_lod_16_quads(tex, state, u, v, lod, out, qm);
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
            Some((tex, _)) => tex.texel_fetch_2d(x, y, lod),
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
        let zero_lod = (0..4).all(|q| qm & (1 << q) == 0 || lod.0[q].eq(Lane4::zero()).mask_all());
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
