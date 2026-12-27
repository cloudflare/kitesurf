// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Attribute resolution, draw entry points, dedup, and clip-cache keys.

use super::msaa;
use super::prelude::*;

/// Per-call vertex cap, leaving room for a full 2048x2048 `gl_VertexID` point sweep
/// (4,194,304 vertices) while draws stream in chunks within the context budget.
pub(super) const MAX_DRAW_VERTICES: usize = MAX_TOTAL_DRAW_VERTS * 4;

/// Bytes one attribute element occupies for default-stride and buffer-bounds checks.
/// A packed `2_10_10_10_REV` element is one 4-byte word regardless of component count.
fn attrib_element_bytes(ty: u32, size: usize, comp_size: usize) -> usize {
    if matches!(
        ty,
        constants::INT_2_10_10_10_REV | constants::UNSIGNED_INT_2_10_10_10_REV
    ) {
        4
    } else {
        size.saturating_mul(comp_size)
    }
}

/// Complete level range `(base, src_max)` a sampler reads, or `None` when incomplete.
pub(super) fn sampled_texture_complete_range(
    tex: &Texture,
    state: &SamplerState,
) -> Option<(usize, usize)> {
    // TEXTURE_BASE_LEVEL/TEXTURE_MAX_LEVEL are texture state, so a bound sampler object only
    // contributes filter modes. Immutable textures clamp the range to their fixed level count.
    let raw_base = tex.sampler.base_level;
    let raw_max = tex.sampler.max_level;
    let (base, max_l) = match tex.immutable_levels() {
        Some(levels) if levels > 0 => {
            let last = levels - 1;
            let base = raw_base.min(last);
            (base, raw_max.max(base).min(last))
        }
        _ => (raw_base, raw_max),
    };
    if base > max_l {
        return None;
    }
    let (w, h) = tex.level_dims(0, base)?;
    if w == 0 || h == 0 {
        return None;
    }
    let faces = match tex.target {
        TextureTarget::CubeMap => 6usize,
        TextureTarget::Tex2D | TextureTarget::Tex2DArray | TextureTarget::Tex3D => 1usize,
    };
    if tex.target == TextureTarget::CubeMap {
        if w != h {
            return None;
        }
        for face in 1..faces {
            match tex.level_dims(face, base) {
                Some((fw, fh)) if fw == w && fh == h => {}
                _ => return None,
            }
        }
    }
    let mip_filtered = state.mip_filter != MipFilterMode::None;
    let last_required = if mip_filtered {
        let p = match tex.immutable_levels() {
            Some(levels) if levels > 0 => levels - 1,
            _ => {
                let depth = if tex.target == TextureTarget::Tex3D {
                    tex.level_depth(0, base).max(1)
                } else {
                    1
                };
                base + w.max(h).max(depth).ilog2() as usize
            }
        };
        p.min(max_l)
    } else {
        base
    };
    if last_required < base {
        return None;
    }
    if mip_filtered {
        let base_format = tex.level_format(0, base);
        let base_gl_format = tex.level_gl_format(0, base);
        for face in 0..faces {
            let (mut lw, mut lh) = (w, h);
            for l in base..=last_required {
                if l > base {
                    lw = (lw / 2).max(1);
                    lh = (lh / 2).max(1);
                }
                if tex.level_dims(face, l) != Some((lw, lh))
                    || tex.level_format(face, l) != base_format
                    || tex.level_gl_format(face, l) != base_gl_format
                {
                    return None;
                }
            }
        }
    }
    let src_max = if mip_filtered { last_required } else { base };
    Some((base, src_max))
}

/// True when a sampler uniform's declared type accepts the bound texture format and compare mode.
fn sampler_type_compatible(sampler: SamplerTypeClass, tex: &Texture, state: &SamplerState) -> bool {
    let Some(format) = tex.level_format(0, state.base_level) else {
        return true;
    };
    let is_depth = format.is_depth();
    let class = format_validation::gl_internal_format_class(
        format_validation::gl_internal_format_for_tex_format(format),
    );
    match sampler {
        SamplerTypeClass::Float => {
            class == format_validation::InternalFormatClass::FloatOrNorm
                && (!is_depth || state.compare_mode == 0)
        }
        SamplerTypeClass::Shadow => {
            is_depth && state.compare_mode == constants::COMPARE_REF_TO_TEXTURE
        }
        SamplerTypeClass::SignedInt => class == format_validation::InternalFormatClass::SignedInt,
        SamplerTypeClass::UnsignedInt => {
            class == format_validation::InternalFormatClass::UnsignedInt
        }
    }
}

impl GlContext {
    /// Resolves active `(location, slot)` pairs into the draw scratch, splitting per-instance
    /// attributes directly. `None` means an enabled attribute has a missing or deleted buffer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn resolve_active_attribs<'a>(
        buffers: &'a IdMap<BufferObject>,
        generic_attribs: &[[f32; 4]; MAX_VERTEX_ATTRIBS],
        generic_classes: &[AttribClass; MAX_VERTEX_ATTRIBS],
        vao: &VertexArray,
        active: &[(u32, u32)],
        integer_slots: u64,
        per_vertex: &mut [ResolvedAttrib],
        per_instance: &mut [ResolvedAttrib],
        data_slices: &mut [&'a [u8]; MAX_VERTEX_ATTRIBS],
    ) -> Option<(usize, usize)> {
        let mut vertex_count = 0;
        let mut instance_count = 0;
        let mut total = 0;
        for &(location, slot) in active {
            let loc = location as usize;
            if loc >= MAX_VERTEX_ATTRIBS || total >= MAX_VERTEX_ATTRIBS {
                continue;
            }
            let Some(attrib) = vao.attribs.get(loc).copied() else {
                continue;
            };
            let data: &'a [u8] = match buffers.get(&attrib.buffer) {
                Some(buffer) => buffer.data.as_slice(),
                None if attrib.enabled => return None,
                None => &[][..],
            };
            let size = attrib.size.clamp(1, 4) as usize;
            let comp_size = type_size(attrib.ty).unwrap_or(4);
            let element_bytes = attrib_element_bytes(attrib.ty, size, comp_size);
            let stride = if attrib.stride > 0 {
                attrib.stride as usize
            } else {
                element_bytes
            };
            let integer_input = (slot as usize) < 64 && integer_slots & (1u64 << slot) != 0;
            let mut generic = generic_attribs
                .get(loc)
                .copied()
                .unwrap_or(VertexAttrib::DEFAULT.generic);
            // An untouched float-class generic supplies integer `[0, 0, 0, 1]` lanes.
            if !attrib.enabled
                && integer_input
                && generic_classes.get(loc) == Some(&AttribClass::Float)
            {
                generic = [
                    f32::from_bits(0),
                    f32::from_bits(0),
                    f32::from_bits(0),
                    f32::from_bits(1),
                ];
            }
            let resolved = ResolvedAttrib {
                slot: slot as usize,
                enabled: attrib.enabled,
                generic,
                data_index: total as u8,
                size,
                comp_size,
                stride,
                offset: attrib.offset,
                ty: attrib.ty,
                normalized: attrib.normalized,
                divisor: attrib.divisor,
                is_float: attrib.ty == constants::FLOAT && !integer_input,
                integer_input,
            };
            if let Some(entry) = data_slices.get_mut(total) {
                *entry = data;
            }
            if attrib.divisor > 0 {
                if let Some(dst) = per_instance.get_mut(instance_count) {
                    *dst = resolved;
                    instance_count += 1;
                }
            } else if let Some(dst) = per_vertex.get_mut(vertex_count) {
                *dst = resolved;
                vertex_count += 1;
            }
            total += 1;
        }
        Some((vertex_count, instance_count))
    }

    /// Refreshes the per-attribute buffer slices for an unchanged resolved layout.
    pub(super) fn refresh_data_slices<'a>(
        buffers: &'a IdMap<BufferObject>,
        vao: &VertexArray,
        active: &[(u32, u32)],
        data_slices: &mut [&'a [u8]; MAX_VERTEX_ATTRIBS],
    ) -> bool {
        let mut total = 0usize;
        for &(location, _slot) in active {
            let loc = location as usize;
            if loc >= MAX_VERTEX_ATTRIBS || total >= MAX_VERTEX_ATTRIBS {
                continue;
            }
            let Some(attrib) = vao.attribs.get(loc).copied() else {
                continue;
            };
            let data: &'a [u8] = match buffers.get(&attrib.buffer) {
                Some(buffer) => buffer.data.as_slice(),
                None if attrib.enabled => return false,
                None => &[][..],
            };
            if let Some(entry) = data_slices.get_mut(total) {
                *entry = data;
            }
            total += 1;
        }
        true
    }

    /// Splats disabled attributes once per draw call, since they never change between batches.
    pub(super) fn splat_generic_attribs(
        attribs: &[ResolvedAttrib],
        inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    ) {
        for attrib in attribs {
            if attrib.enabled {
                continue;
            }
            for (comp, value) in attrib.generic.iter().enumerate() {
                if let Some(dst) = inputs.get_mut(attrib.slot.saturating_add(comp)) {
                    *dst = Lane16::splat_f32(*value);
                }
            }
        }
    }

    /// Fills `inputs` for one 16-lane batch, fetching each instance element at most once.
    #[inline(never)]
    pub(super) fn fetch_attrib_inputs_instanced(
        per_vertex: &[ResolvedAttrib],
        per_instance: &[ResolvedAttrib],
        data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
        indices: &[u32; 16],
        instances: &[u32; 16],
        runs: LaneRuns,
        inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    ) {
        let data_mask = MAX_VERTEX_ATTRIBS - 1;
        if !per_instance.is_empty() {
            match classify_instance_lanes(instances) {
                InstanceLanes::Same(instance) => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            write_float_element(
                                attrib,
                                data,
                                instance_base(attrib, instance),
                                inputs,
                            );
                        } else {
                            fetch_generic_instance_wide(attrib, data, instances, inputs);
                        }
                    }
                }
                InstanceLanes::Halves(first, second) => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            fetch_float_instance_halves(attrib, data, first, second, inputs);
                        } else {
                            fetch_generic_instance_wide(attrib, data, instances, inputs);
                        }
                    }
                }
                InstanceLanes::Mixed => {
                    for attrib in per_instance {
                        if !attrib.enabled {
                            continue;
                        }
                        let data = data_slices[attrib.data_index as usize & data_mask];
                        if attrib.is_float {
                            fetch_float_instance_runs(attrib, data, instances, inputs);
                        } else {
                            fetch_generic_instance_wide(attrib, data, instances, inputs);
                        }
                    }
                }
            }
        }
        for attrib in per_vertex {
            if !attrib.enabled {
                continue;
            }
            let data = data_slices[attrib.data_index as usize & data_mask];
            if attrib.is_float {
                fetch_float_vertex(attrib, data, indices, runs.sequential, runs.halves, inputs);
            } else {
                fetch_generic_vertex_wide(attrib, data, indices, inputs);
            }
        }
    }

    /// Validates the element index type, bound element buffer and offset alignment, returning
    /// `(buffer_id, index_size)`.
    pub(super) fn element_draw_target(&mut self, ty: u32, offset: usize) -> Option<(u32, usize)> {
        let size = match ty {
            constants::UNSIGNED_BYTE => 1,
            constants::UNSIGNED_SHORT => 2,
            constants::UNSIGNED_INT => {
                if self.api == GlApi::WebGl1 && !self.enabled_extensions.oes_element_index_uint {
                    self.set_error(constants::INVALID_ENUM);
                    return None;
                }
                4
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        };
        let id = self
            .vaos
            .get(&self.bound_vao)
            .map_or(0, |v| v.element_buffer);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        if !offset.is_multiple_of(size) {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        Some((id, size))
    }

    /// Computes an index slice's range, restart sentinel presence, and sequentiality in one pass.
    fn compute_index_scratch_meta(indices: &[u32], restart: Option<u32>) -> IndexScratchMeta {
        let first = indices.first().copied().unwrap_or(0);
        let mut sequential = !indices.is_empty()
            && u32::try_from(indices.len())
                .ok()
                .and_then(|len| first.checked_add(len))
                .is_some();
        let mut range: Option<(u64, u64)> = None;
        let mut has_restart = false;
        for (position, &value) in indices.iter().enumerate() {
            if Some(value) == restart {
                has_restart = true;
                sequential = false;
            } else {
                let wide = u64::from(value);
                range = Some(match range {
                    Some((min, max)) => (min.min(wide), max.max(wide)),
                    None => (wide, wide),
                });
                sequential &= value == first.wrapping_add(position as u32);
            }
        }
        IndexScratchMeta {
            range,
            has_restart,
            sequential,
        }
    }

    /// Reads `count` element indices into the shared scratch, reusing its capacity and skipping
    /// the decode when the same element-buffer range is still staged.
    pub(super) fn read_indices(&mut self, ty: u32, offset: usize, count: usize) -> bool {
        let Some((id, size)) = self.element_draw_target(ty, offset) else {
            return false;
        };
        let Some((data_len, version)) = self
            .buffers
            .get(&id)
            .map(|buffer| (buffer.data.len(), buffer.version))
        else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let Some(end) = count.checked_mul(size).and_then(|n| offset.checked_add(n)) else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        if end > data_len {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        // The staged index scratch is a draw transient too, so it obeys the same cap.
        if count.saturating_mul(size_of::<u32>()) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        let source = IndexSource {
            buffer: id,
            version,
            ty,
            offset,
            count,
        };
        if self.index_scratch_source == Some(source) && self.index_scratch.len() == count {
            return true;
        }
        #[cfg(test)]
        {
            self.index_decodes += 1;
        }
        let mut out = std::mem::take(&mut self.index_scratch);
        out.clear();
        out.reserve(count);
        let decoded = match self
            .buffers
            .get(&id)
            .and_then(|buffer| buffer.data.get(offset..end))
        {
            Some(bytes) => {
                match size {
                    1 => out.extend(bytes.iter().map(|&byte| byte as u32)),
                    2 => {
                        let (elements, _) = bytes.as_chunks::<2>();
                        out.extend(
                            elements
                                .iter()
                                .map(|&[lo, hi]| u16::from_le_bytes([lo, hi]) as u32),
                        );
                    }
                    _ => {
                        let (elements, _) = bytes.as_chunks::<4>();
                        out.extend(
                            elements
                                .iter()
                                .map(|&[a, b, c, d]| u32::from_le_bytes([a, b, c, d])),
                        );
                    }
                }
                true
            }
            None => false,
        };
        self.recycle_index_scratch(out);
        if !decoded {
            self.index_scratch_source = None;
            self.index_scratch_meta = IndexScratchMeta::default();
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        if self.index_scratch.len() == count {
            let restart = self.restart_index_for(ty);
            let meta = Self::compute_index_scratch_meta(&self.index_scratch, restart);
            self.index_scratch_meta = meta;
            self.index_scratch_source = Some(source);
        } else {
            self.index_scratch_source = None;
            self.index_scratch_meta = IndexScratchMeta::default();
        }
        true
    }

    /// True when every active uniform block has a bound buffer covering its data size.
    fn validate_draw_uniform_blocks(&mut self) -> bool {
        let valid = {
            let Some(program) = self.current_program.and_then(|pid| self.programs.get(&pid)) else {
                return true;
            };
            (0..program.block_data_sizes.len()).all(|index| {
                let data_size = program.block_data_sizes[index] as usize;
                let point = program.block_bindings.get(index).copied().unwrap_or(0) as usize;
                let Some(Some(binding)) = self.ubo_bindings.get(point) else {
                    return false;
                };
                let Some(buffer_len) = self.buffers.get(&binding.id).map(|b| b.data.len()) else {
                    return false;
                };
                let available = match binding.size {
                    Some(size) => size.min(buffer_len.saturating_sub(binding.offset)),
                    None => buffer_len.saturating_sub(binding.offset),
                };
                available >= data_size
            })
        };
        if !valid {
            self.set_error(constants::INVALID_OPERATION);
        }
        valid
    }

    /// Fails with `INVALID_OPERATION` when no linked program is current.
    fn draw_program_ready(&mut self) -> bool {
        let ready = self
            .current_program
            .and_then(|pid| self.programs.get(&pid))
            .is_some_and(|program| program.linked && program.compiled.is_some());
        if !ready {
            self.set_error(constants::INVALID_OPERATION);
        }
        ready
    }

    /// WebGL §6.12 / §5.14.3: with the stencil test enabled on a stencil-capable draw target,
    /// the front and back reference values, value masks, and write masks must match.
    fn validate_draw_stencil_settings(&mut self) -> bool {
        let has_stencil = if self.bound_draw_fbo == 0 {
            self.default_target.stencil.is_some()
        } else {
            self.framebuffers
                .get(&self.bound_draw_fbo)
                .is_some_and(|fbo| fbo.stencil.is_some())
        };
        let front = self.stencil_state.front;
        let back = self.stencil_state.back;
        let mismatch = front.ref_val != back.ref_val
            || front.read_mask != back.read_mask
            || front.write_mask != back.write_mask;
        if self.cap_bits & CAP_STENCIL_TEST != 0 && has_stencil && mismatch {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        true
    }

    /// Fails with `INVALID_FRAMEBUFFER_OPERATION` when the draw FBO is incomplete.
    pub(super) fn draw_framebuffer_ready(&mut self) -> bool {
        let discard = self.raster_discard_enabled();
        if !discard
            && self.framebuffer_status_bound(self.bound_draw_fbo) != constants::FRAMEBUFFER_COMPLETE
        {
            self.set_error(constants::INVALID_FRAMEBUFFER_OPERATION);
            return false;
        }
        if !discard {
            let missing_outputs = self.current_program.is_some_and(|pid| {
                self.programs
                    .get(&pid)
                    .and_then(|program| program.compiled.as_ref())
                    .is_some_and(|compiled| {
                        let declared = compiled.fs.reflection.color_output_count as usize;
                        // WebGL 1 auto-declares gl_FragColor/gl_FragData even when the shader
                        // writes no color; such a shader has no output for any active buffer.
                        let outputs = if !Self::fragment_writes_any_value(&compiled.fs)
                            && self.api == GlApi::WebGl1
                        {
                            0
                        } else {
                            declared
                        };
                        let default_buffers = [self.default_draw_buffer, None, None, None];
                        let buffers = if self.bound_draw_fbo == 0 {
                            &default_buffers
                        } else {
                            match self.framebuffers.get(&self.bound_draw_fbo) {
                                Some(fbo) => &fbo.draw_buffers,
                                None => &default_buffers,
                            }
                        };
                        let fbo_colors = if self.bound_draw_fbo == 0 {
                            None
                        } else {
                            self.framebuffers
                                .get(&self.bound_draw_fbo)
                                .map(|fbo| fbo.colors)
                        };
                        self.color_mask.iter().any(|m| *m)
                            && buffers.iter().enumerate().any(|(i, slot)| {
                                let Some(att) = *slot else {
                                    return false;
                                };
                                let has_image = match fbo_colors {
                                    None => true,
                                    Some(colors) => colors.get(att).and_then(|c| *c).is_some(),
                                };
                                has_image && i >= outputs
                            })
                    })
            });
            if missing_outputs {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            }
            if !self.validate_draw_fragment_output_types() {
                return false;
            }
        }
        if !self.validate_draw_stencil_settings() {
            return false;
        }
        let mut feedback_loop = false;
        let mut incompatible_sampler = false;
        let mut conflicting_sampler = false;
        let fbo = self.framebuffers.get(&self.bound_draw_fbo);
        if let Some(pid) = self.current_program {
            if let Some(program) = self.programs.get(&pid) {
                let has_samplers =
                    !program.vs_sampler_slots.is_empty() || !program.fs_sampler_slots.is_empty();
                if has_samplers {
                    let mut unit_types: [Option<(TextureTarget, SamplerTypeClass)>;
                        MAX_TEXTURE_UNITS] = [None; MAX_TEXTURE_UNITS];
                    'stages: for (slots, targets, units, classes) in [
                        (
                            &program.vs_sampler_slots,
                            &program.vs_sampler_targets,
                            &program.vs_sampler_units,
                            &program.vs_sampler_classes,
                        ),
                        (
                            &program.fs_sampler_slots,
                            &program.fs_sampler_targets,
                            &program.fs_sampler_units,
                            &program.fs_sampler_classes,
                        ),
                    ] {
                        for (index, &slot) in slots.iter().enumerate() {
                            let Some(&unit_value) = units.get(slot as usize) else {
                                continue;
                            };
                            let unit = unit_value as usize;
                            if unit >= MAX_TEXTURE_UNITS {
                                continue;
                            }
                            let target =
                                targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
                            let class = classes
                                .get(index)
                                .copied()
                                .unwrap_or(SamplerTypeClass::Float);
                            let sampler_type = (target, class);
                            match unit_types[unit] {
                                Some(existing) if existing != sampler_type => {
                                    conflicting_sampler = true;
                                    break 'stages;
                                }
                                Some(_) => {}
                                None => unit_types[unit] = Some(sampler_type),
                            }
                            let tex_id = match target {
                                TextureTarget::CubeMap => self.bound_textures_cube[unit],
                                TextureTarget::Tex2DArray => self.bound_textures_array[unit],
                                TextureTarget::Tex3D => self.bound_textures_3d[unit],
                                TextureTarget::Tex2D => self.bound_textures[unit],
                            };
                            if tex_id == 0 {
                                continue;
                            }
                            let Some(tex) = self.textures.get(&tex_id) else {
                                continue;
                            };
                            let sampler_id = self.bound_samplers[unit];
                            let state = if sampler_id != 0 {
                                self.samplers
                                    .get(&sampler_id)
                                    .copied()
                                    .unwrap_or(tex.sampler)
                            } else {
                                tex.sampler
                            };
                            if !sampler_type_compatible(class, tex, &state) {
                                incompatible_sampler = true;
                                break 'stages;
                            }
                            let Some(fbo) = fbo else { continue };
                            let Some((base, src_max)) = sampled_texture_complete_range(tex, &state)
                            else {
                                continue;
                            };
                            let attachment_hit = fbo
                                .colors
                                .iter()
                                .flatten()
                                .chain(fbo.depth.iter())
                                .chain(fbo.stencil.iter())
                                .any(|att| match *att {
                                    Attachment::Texture { id, level, .. } => {
                                        id == tex_id && {
                                            let l = level.max(0) as usize;
                                            l >= base && l <= src_max
                                        }
                                    }
                                    Attachment::Renderbuffer { .. } => false,
                                });
                            if attachment_hit {
                                feedback_loop = true;
                                break 'stages;
                            }
                        }
                    }
                }
            }
        }
        if incompatible_sampler || feedback_loop || conflicting_sampler {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        if !self.validate_draw_uniform_blocks() {
            return false;
        }
        // An evicted target is rebuilt from its attachments before the draw writes to it.
        self.ensure_fbo_hydrated(self.bound_draw_fbo);
        true
    }

    /// Caps a draw against the context budget and the per-call vertex cap.
    pub(super) fn draw_within_budget(&mut self, vertices: usize) -> bool {
        // Chunking prices the compact clip transient against the budget, so only a budget
        // too small for one fixed `ClipVertex`, or a draw past the per-call cap, is refused.
        if self.max_memory_bytes < size_of::<ClipVertex>() || vertices > MAX_DRAW_VERTICES {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    /// Compact clip bytes one vertex costs at `varying_slots` varyings, never the 276 B
    /// `ClipVertex`: the buffer grows by exactly `5 + slots` floats per vertex.
    pub(super) fn clip_bytes_per_vert(varying_slots: usize) -> usize {
        (CLIP_HEADER_FLOATS + varying_slots.min(MAX_VARYING_SLOTS)) * size_of::<f32>()
    }

    /// Varying slots the bound program's compact clip stride carries; 0 without a program.
    pub(super) fn active_varying_slots(&self) -> usize {
        self.current_program
            .and_then(|pid| self.programs.get(&pid))
            .and_then(|program| program.compiled.as_ref())
            .map_or(0, |compiled| compiled.total_varying_slots as usize)
    }

    /// Clip-vertex transient per streamed chunk: the budget's share at the bound program's
    /// compact stride, capped so one pass never shades an unbounded batch.
    pub(super) fn draw_chunk_verts(&self) -> usize {
        let bytes = Self::clip_bytes_per_vert(self.active_varying_slots()).max(1);
        (self.max_memory_bytes.min(MAX_DRAW_CHUNK_BYTES) / bytes).clamp(1, MAX_DRAW_CHUNK_VERTS)
    }

    /// Vertices one instanced raster pass may batch at the bound program's compact stride.
    /// The batch is a transient, so it shares the budget with the clip chunk rather than
    /// pinning a fixed 5 MiB inside a context that cannot afford it.
    pub(super) fn instanced_batch_verts(&self) -> usize {
        let bytes = Self::clip_bytes_per_vert(self.active_varying_slots()).max(1);
        let cap = MAX_INSTANCED_BATCH_BYTES.min(self.max_memory_bytes);
        (cap / bytes).clamp(1, MAX_DRAW_CHUNK_VERTS)
    }

    /// True when a single-pass draw of `vertices` clip vertices fits the context budget.
    pub(super) fn draw_whole_within_budget(&mut self, vertices: usize) -> bool {
        if vertices.saturating_mul(size_of::<ClipVertex>()) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    /// Draws a primitive that cannot stream, refusing it when one pass exceeds the budget.
    pub(super) fn draw_unstreamed(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        if !self.draw_whole_within_budget(indices.len()) {
            return;
        }
        self.draw_indices(primitive, indices, base_instance, 1, sequential, dedup_key);
    }

    /// WebGL 1 `ANGLE_instanced_arrays` requires an active enabled attribute with divisor zero.
    pub(super) fn webgl1_instanced_divisor_ok(&mut self) -> bool {
        if self.api != GlApi::WebGl1 || !self.enabled_extensions.angle_instanced_arrays {
            return true;
        }
        let Some(pid) = self.current_program else {
            return true;
        };
        let Some(compiled) = self
            .programs
            .get(&pid)
            .and_then(|program| program.compiled.as_ref())
        else {
            return true;
        };
        if compiled.attributes.is_empty() {
            return true;
        }
        let vao = self.vaos.get(&self.bound_vao).unwrap_or(&EMPTY_VAO);
        let mut any_enabled = false;
        for attrib in &compiled.attributes {
            if attrib.builtin {
                continue;
            }
            let cols = attribute_columns(attrib.ty);
            for col in 0..cols {
                let location = attrib.location + col as u32;
                let Some(entry) = vao.attribs.get(location as usize) else {
                    continue;
                };
                if entry.enabled {
                    any_enabled = true;
                    if entry.divisor == 0 {
                        return true;
                    }
                }
            }
        }
        if any_enabled {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        true
    }

    /// Base type class an active shader attribute input requires.
    fn shader_attrib_class(ty: GlType) -> AttribClass {
        match ty {
            GlType::Int | GlType::IVec2 | GlType::IVec3 | GlType::IVec4 => AttribClass::SignedInt,
            GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4 => {
                AttribClass::UnsignedInt
            }
            _ => AttribClass::Float,
        }
    }

    /// True when the fragment shader produces any value at all. A shader whose body only
    /// stores and returns the never-written auto-declared `gl_FragColor` has no real output.
    fn fragment_writes_any_value(fs: &crate::shader::ir::CompiledShader) -> bool {
        if !fs.const_inits.is_empty() || !fs.uniform_inits.is_empty() {
            return true;
        }
        use crate::shader::ir::Op;
        use crate::shader::vm::fast_op::Tag;
        let is_output_only = |op: &Op| {
            matches!(
                op,
                Op::StoreOutput { .. } | Op::VecStoreOutput { .. } | Op::ReturnVec4 { .. }
            )
        };
        if let Some(ops) = fs.fast_ops.as_deref() {
            return ops.iter().any(|op| {
                !matches!(
                    op.tag(),
                    Tag::StoreOutput | Tag::VecStoreOutput | Tag::ReturnVec4
                )
            });
        }
        fs.ops.iter().any(|op| !is_output_only(op))
    }

    /// Fragment output base type of the active shader at draw-buffer `location`.
    fn fragment_output_class(
        compiled: &crate::shader::CompiledProgram,
        location: usize,
    ) -> format_validation::InternalFormatClass {
        for output in &compiled.fs.reflection.color_outputs {
            let width = if output.is_array {
                output.array_len as usize
            } else {
                1
            };
            let base = output.location as usize;
            if location >= base && location < base.saturating_add(width) {
                return match output.ty {
                    GlType::Int | GlType::IVec2 | GlType::IVec3 | GlType::IVec4 => {
                        format_validation::InternalFormatClass::SignedInt
                    }
                    GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4 => {
                        format_validation::InternalFormatClass::UnsignedInt
                    }
                    _ => format_validation::InternalFormatClass::FloatOrNorm,
                };
            }
        }
        format_validation::InternalFormatClass::FloatOrNorm
    }

    /// Validates fragment shader output base types against bound draw color attachment classes.
    fn validate_draw_fragment_output_types(&mut self) -> bool {
        let Some(program) = self
            .current_program
            .and_then(|pid| self.programs.get(&pid))
            .and_then(|program| program.compiled.as_deref())
        else {
            return true;
        };
        let draw_fbo = self.bound_draw_fbo;
        let default_buffers = [Some(0), None, None, None];
        let buffers = if draw_fbo == 0 {
            &default_buffers
        } else {
            match self.framebuffers.get(&draw_fbo) {
                Some(fbo) => &fbo.draw_buffers,
                None => return true,
            }
        };
        let valid = buffers.iter().enumerate().all(|(location, slot)| {
            let Some(attachment_index) = slot else {
                return true;
            };
            let Some(attachment_class) = self.color_attachment_class(draw_fbo, *attachment_index)
            else {
                return true;
            };
            Self::fragment_output_class(program, location) == attachment_class
        });
        if !valid {
            self.set_error(constants::INVALID_OPERATION);
        }
        valid
    }

    /// Validates enabled attribute bindings and active shader input type classes before a draw.
    fn validate_draw_attrib_state(&mut self) -> bool {
        let valid = {
            let vao = self.vaos.get(&self.bound_vao).unwrap_or(&EMPTY_VAO);
            let bound = vao
                .attribs
                .iter()
                .filter(|attrib| attrib.enabled)
                .all(|attrib| attrib.buffer != 0 && self.buffers.contains_key(&attrib.buffer));
            if !bound {
                false
            } else if self.api != GlApi::WebGl2 {
                true
            } else if let Some(program) = self
                .current_program
                .and_then(|pid| self.programs.get(&pid))
                .and_then(|program| program.compiled.as_deref())
            {
                program.attributes.iter().all(|attrib| {
                    if attrib.builtin {
                        return true;
                    }
                    let expected = Self::shader_attrib_class(attrib.ty);
                    let cols = attribute_columns(attrib.ty);
                    (0..cols).all(|col| {
                        let location = (attrib.location + col as u32) as usize;
                        let Some(entry) = vao.attribs.get(location) else {
                            return true;
                        };
                        let supplied = if entry.enabled {
                            entry.pointer_class()
                        } else {
                            self.generic_classes[location]
                        };
                        supplied == expected
                    })
                })
            } else {
                true
            }
        };
        if !valid {
            self.set_error(constants::INVALID_OPERATION);
        }
        valid
    }

    /// Validates active attribute buffers cover the accessed vertex and instance range.
    fn validate_draw_attrib_bounds(
        &mut self,
        vertex_range: Option<(u64, u64)>,
        base_instance: u32,
        instance_count: u32,
    ) -> bool {
        let valid = {
            let vao = self.vaos.get(&self.bound_vao).unwrap_or(&EMPTY_VAO);
            let Some(program) = self
                .current_program
                .and_then(|pid| self.programs.get(&pid))
                .and_then(|program| program.compiled.as_deref())
            else {
                return true;
            };
            program.attributes.iter().all(|attrib| {
                if attrib.builtin {
                    return true;
                }
                let cols = attribute_columns(attrib.ty);
                (0..cols).all(|col| {
                    let location = (attrib.location + col as u32) as usize;
                    let Some(entry) = vao.attribs.get(location).copied() else {
                        return true;
                    };
                    if !entry.enabled {
                        return true;
                    }
                    let Some(buffer) = self.buffers.get(&entry.buffer) else {
                        return false;
                    };
                    let size = entry.size.clamp(1, 4) as usize;
                    let comp_size = type_size(entry.ty).unwrap_or(4);
                    let element_bytes = attrib_element_bytes(entry.ty, size, comp_size) as u64;
                    let stride = if entry.stride > 0 {
                        entry.stride as u64
                    } else {
                        element_bytes
                    };
                    let offset = entry.offset as u64;
                    let required = if entry.divisor == 0 {
                        let Some((_min_vertex, max_vertex)) = vertex_range else {
                            return true;
                        };
                        max_vertex
                            .checked_mul(stride)
                            .and_then(|base| base.checked_add(offset))
                            .and_then(|base| base.checked_add(element_bytes))
                    } else {
                        if instance_count == 0 {
                            return true;
                        }
                        let last_instance =
                            u64::from(base_instance) + u64::from(instance_count.saturating_sub(1));
                        let last_element = last_instance / u64::from(entry.divisor.max(1));
                        last_element
                            .checked_mul(stride)
                            .and_then(|base| base.checked_add(offset))
                            .and_then(|base| base.checked_add(element_bytes))
                    };
                    required.is_some_and(|required| required <= buffer.data.len() as u64)
                })
            })
        };
        if !valid {
            self.set_error(constants::INVALID_OPERATION);
        }
        valid
    }

    /// Fixed-index restart sentinel for `ty` in WebGL 2; `None` in WebGL 1.
    fn restart_index_for(&self, ty: u32) -> Option<u32> {
        if self.api != GlApi::WebGl2 {
            return None;
        }
        match ty {
            constants::UNSIGNED_BYTE => Some(u32::from(u8::MAX)),
            constants::UNSIGNED_SHORT => Some(u32::from(u16::MAX)),
            constants::UNSIGNED_INT => Some(u32::MAX),
            _ => None,
        }
    }

    /// Inclusive `min..=max` index range in `index_scratch`, when any index is staged.
    /// WebGL 2 fixed-index primitive restart sentinels are excluded from the range.
    fn staged_index_range(&self) -> Option<(u64, u64)> {
        if self.index_scratch_source.is_some() {
            return self.index_scratch_meta.range;
        }
        let mut values = self.index_scratch.iter().copied();
        let first = values.next()?;
        let (mut min, mut max) = (first, first);
        for value in values {
            min = min.min(value);
            max = max.max(value);
        }
        Some((u64::from(min), u64::from(max)))
    }

    #[inline(never)]
    pub fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if first < 0 || count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !self.draw_program_ready() {
            return;
        }
        if !self.prepare_tf_draw(primitive, count as usize, 1, false) {
            return;
        }
        if !self.validate_draw_attrib_state() {
            return;
        }
        if count == 0 {
            return;
        }
        let range = Some((first as u64, first as u64 + count as u64 - 1));
        if !self.validate_draw_attrib_bounds(range, 0, 1) {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        if self.tf_capture_active() && !self.draw_whole_within_budget(count as usize) {
            return;
        }
        if self.raster_discard_enabled() && !self.tf_capture_active() {
            return;
        }
        self.draw_sequential(primitive, first, count as usize, 1);
    }

    #[inline(never)]
    pub fn draw_elements(&mut self, mode: u32, count: i32, ty: u32, offset: usize) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !self.prepare_tf_draw(primitive, count as usize, 1, true) {
            return;
        }
        if self.element_draw_target(ty, offset).is_none() {
            return;
        }
        if !self.draw_program_ready() {
            return;
        }
        if !self.validate_draw_attrib_state() {
            return;
        }
        if count == 0 {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        let index_range = self.staged_index_range();
        if !self.validate_draw_attrib_bounds(index_range, 0, 1) {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        self.draw_scratch_indices(primitive, 0, 1, false);
    }

    #[inline(never)]
    pub fn draw_arrays_instanced(
        &mut self,
        mode: u32,
        first: i32,
        count: i32,
        instance_count: i32,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if first < 0 || count < 0 || instance_count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !self.draw_program_ready() {
            return;
        }
        if !self.prepare_tf_draw(primitive, count as usize, instance_count as u32, false) {
            return;
        }
        if !self.validate_draw_attrib_state() {
            return;
        }
        if count == 0 || instance_count == 0 {
            return;
        }
        let range = Some((first as u64, first as u64 + count as u64 - 1));
        if !self.validate_draw_attrib_bounds(range, 0, instance_count as u32) {
            return;
        }
        if !self.webgl1_instanced_divisor_ok() {
            return;
        }
        let vertices = (count as usize).saturating_mul(instance_count as usize);
        if !self.draw_within_budget(vertices) {
            return;
        }
        if self.tf_capture_active() && !self.draw_whole_within_budget(vertices) {
            return;
        }
        if self.raster_discard_enabled() && !self.tf_capture_active() {
            return;
        }
        self.draw_sequential(primitive, first, count as usize, instance_count as u32);
    }

    #[inline(never)]
    pub fn draw_elements_instanced(
        &mut self,
        mode: u32,
        count: i32,
        ty: u32,
        offset: usize,
        instance_count: i32,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if count < 0 || instance_count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !self.prepare_tf_draw(primitive, count as usize, instance_count as u32, true) {
            return;
        }
        if self.element_draw_target(ty, offset).is_none() {
            return;
        }
        if !self.draw_program_ready() {
            return;
        }
        if !self.validate_draw_attrib_state() {
            return;
        }
        if count == 0 || instance_count == 0 {
            return;
        }
        if !self.webgl1_instanced_divisor_ok() {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        let index_range = self.staged_index_range();
        if !self.validate_draw_attrib_bounds(index_range, 0, instance_count as u32) {
            return;
        }
        let vertices = (count as usize).saturating_mul(instance_count as usize);
        if !self.draw_within_budget(vertices) {
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        self.draw_scratch_indices(primitive, 0, instance_count as u32, false);
    }

    #[inline(never)]
    pub fn draw_range_elements(
        &mut self,
        mode: u32,
        start: u32,
        end: u32,
        count: i32,
        ty: u32,
        offset: usize,
    ) {
        if !self.draw_framebuffer_ready() {
            return;
        }
        if end < start || count < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(primitive) = PrimitiveMode::from_gl(mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !self.prepare_tf_draw(primitive, count as usize, 1, true) {
            return;
        }
        if self.element_draw_target(ty, offset).is_none() {
            return;
        }
        if !self.draw_program_ready() {
            return;
        }
        if !self.validate_draw_attrib_state() {
            return;
        }
        if count == 0 {
            return;
        }
        if !self.draw_within_budget(count as usize) {
            return;
        }
        if !self.read_indices(ty, offset, count as usize) {
            return;
        }
        let index_range = self.staged_index_range();
        if !self.validate_draw_attrib_bounds(index_range, 0, 1) {
            return;
        }
        if self.raster_discard_enabled() {
            return;
        }
        self.draw_scratch_indices(primitive, 0, 1, false);
    }

    /// Fills `index_scratch` with `count` indices starting at `base`.
    pub(super) fn fill_index_scratch(&mut self, base: u32, count: usize) {
        self.index_scratch_source = None;
        self.index_scratch_meta = IndexScratchMeta::default();
        self.index_scratch.clear();
        self.index_scratch.reserve(count);
        for i in 0..count {
            self.index_scratch.push(base.wrapping_add(i as u32));
        }
    }

    /// Fills `index_scratch` with `count` sequential indices and draws them in chunks.
    pub(super) fn draw_sequential(
        &mut self,
        primitive: PrimitiveMode,
        first: i32,
        count: usize,
        instance_count: u32,
    ) {
        if self.tf_capture_active() {
            self.fill_index_scratch(first as u32, count);
            self.draw_scratch_indices(primitive, 0, instance_count, true);
            return;
        }
        let chunk = self.draw_chunk_verts();
        if count <= chunk {
            self.fill_index_scratch(first as u32, count);
            self.draw_scratch_indices(primitive, 0, instance_count, true);
            return;
        }
        // Stream one chunk of sequential indices at a time, so a huge `drawArrays` never
        // stages its whole index list. A fan or loop cannot stream, so it is bounded first.
        if matches!(
            primitive,
            PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop
        ) && !self.draw_whole_within_budget(count)
        {
            return;
        }
        let base = first as u32;
        for instance in 0..instance_count {
            let mut off = 0;
            while let Some((start, end)) = next_draw_chunk(primitive, count, chunk, &mut off) {
                self.fill_index_scratch(base.wrapping_add(start as u32), end - start);
                self.draw_scratch_indices(primitive, instance, 1, true);
            }
        }
    }

    /// Draws the indices staged in `index_scratch` in chunks, then returns them to the pool.
    pub(super) fn draw_scratch_indices(
        &mut self,
        primitive: PrimitiveMode,
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
    ) {
        let indices = std::mem::take(&mut self.index_scratch);
        let source = self.index_scratch_source;
        let meta = self.index_scratch_meta;
        let has_cached_meta = source.is_some();
        let restart = if sequential || (has_cached_meta && !meta.has_restart) {
            None
        } else {
            source.and_then(|source| self.restart_index_for(source.ty))
        };
        let is_sequential = sequential || (has_cached_meta && meta.sequential);
        // Restart indices split the stream into independent primitive runs: each run resets
        // topology, strip winding parity, and fan/loop anchors.
        if let Some(restart) = restart {
            let mut start = 0usize;
            for pos in 0..=indices.len() {
                if pos < indices.len() && indices[pos] != restart {
                    continue;
                }
                if start < pos {
                    let dedup_key = source.map(|source| IndexSlice {
                        source,
                        start,
                        end: pos,
                    });
                    self.draw_chunked(
                        primitive,
                        &indices[start..pos],
                        base_instance,
                        instance_count,
                        sequential,
                        dedup_key,
                    );
                }
                start = pos + 1;
            }
            self.recycle_index_scratch(indices);
            return;
        }
        let dedup_key = if is_sequential {
            None
        } else {
            source.map(|source| IndexSlice {
                source,
                start: 0,
                end: indices.len(),
            })
        };
        self.draw_chunked(
            primitive,
            &indices,
            base_instance,
            instance_count,
            is_sequential,
            dedup_key,
        );
        self.recycle_index_scratch(indices);
    }

    /// Streams one draw through `draw_indices` in cache-sized chunks.
    pub(super) fn draw_chunked(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        if self.tf_capture_active() {
            self.draw_indices(
                primitive,
                indices,
                base_instance,
                instance_count,
                sequential,
                None,
            );
            return;
        }
        let chunk = self.draw_chunk_verts();
        if indices.len() > chunk {
            for instance in 0..instance_count {
                let base = base_instance.wrapping_add(instance);
                self.draw_instance_chunks(primitive, indices, base, chunk, sequential, dedup_key);
            }
            return;
        }
        // Whole-index instances pack into one vertex batch up to `chunk` vertices.
        let inst_step = (chunk / indices.len().max(1)).max(1) as u32;
        let mut done = 0u32;
        while done < instance_count {
            let group = inst_step.min(instance_count - done);
            self.draw_indices(
                primitive,
                indices,
                base_instance.wrapping_add(done),
                group,
                sequential,
                dedup_key,
            );
            done += group;
        }
    }

    /// Streams one instance's `indices` through `draw_indices` in bounded chunks.
    pub(super) fn draw_instance_chunks(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        chunk: usize,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        // A fan, a loop, or a budget below one strip pair cannot stream without breaking
        // topology, so those draws are bounded as a single pass.
        let streamable = match primitive {
            PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop => false,
            PrimitiveMode::TriangleStrip => chunk >= 4,
            _ => true,
        };
        if !streamable {
            self.draw_unstreamed(primitive, indices, base_instance, sequential, dedup_key);
            return;
        }
        let base_start = dedup_key.map_or(0, |key| key.start);
        let mut off = 0;
        while let Some((start, end)) = next_draw_chunk(primitive, indices.len(), chunk, &mut off) {
            let chunk_key = dedup_key.map(|key| IndexSlice {
                start: base_start + start,
                end: base_start + end,
                ..key
            });
            self.draw_indices(
                primitive,
                &indices[start..end],
                base_instance,
                1,
                sequential,
                chunk_key,
            );
        }
    }

    /// Keeps a reused scratch allocation unless a one-off draw grew it past the retain cap.
    pub(super) fn recycle_index_scratch(&mut self, indices: Vec<u32>) {
        if indices.capacity().saturating_mul(size_of::<u32>()) <= MAX_RETAINED_SCRATCH_BYTES {
            self.index_scratch = indices;
        } else {
            self.index_scratch_source = None;
            self.index_scratch_meta = IndexScratchMeta::default();
        }
    }

    /// Advances the dedup stamp generation, clearing both stamp tables only on wrap.
    pub(super) fn next_dedup_gen(&mut self) -> u32 {
        let gen = self.dedup_gen.wrapping_add(1);
        if gen == 0 {
            self.remap_stamp.fill(0);
            self.dedup_stamp.fill(0);
            self.dedup_gen = 1;
        } else {
            self.dedup_gen = gen;
        }
        self.dedup_gen
    }

    /// Exact index-slice equality with 16-byte vector compares, replacing the byte-wise memcmp.
    pub(super) fn indices_match(a: &[u32], b: &[u32]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let (a_quads, a_rem) = a.as_chunks::<4>();
        let (b_quads, b_rem) = b.as_chunks::<4>();
        for (left, right) in a_quads.iter().zip(b_quads.iter()) {
            if left != right {
                return false;
            }
        }
        match (a_rem, b_rem) {
            ([], []) => true,
            ([a0], [b0]) => a0 == b0,
            ([a0, a1], [b0, b1]) => a0 == b0 && a1 == b1,
            ([a0, a1, a2], [b0, b1, b2]) => a0 == b0 && a1 == b1 && a2 == b2,
            _ => false,
        }
    }

    /// Loads a cached mapping for `key` into the active scratch, skipping all index work.
    #[inline(never)]
    pub(super) fn try_dedup_cache_hit(&mut self, key: IndexSlice, len: usize) -> bool {
        let Some(position) = self.dedup_cache.find(key) else {
            return false;
        };
        if self.dedup_cache.entries[position].remapped.len() != len {
            return false;
        }
        self.dedup_cache.touch(position);
        let entry = &self.dedup_cache.entries[position];
        if self.dedup_cache_valid && self.dedup_cache_key == Some(key) {
            self.dedup_token = entry.token;
            return true;
        }
        self.used_verts.clear();
        self.used_verts.extend_from_slice(&entry.used_verts);
        self.dedup_remapped.clear();
        self.dedup_remapped.extend_from_slice(&entry.remapped);
        self.dedup_token = entry.token;
        self.dedup_cache_valid = true;
        self.dedup_cache_key = Some(key);
        // `dedup_cached_indices` named the replaced mapping, so drop it until the next rebuild.
        self.dedup_cached_indices.clear();
        true
    }

    /// Copies the active dense mapping into the bounded cross-draw cache under `key`.
    #[inline(never)]
    pub(super) fn store_dedup_entry(&mut self, key: IndexSlice) {
        let entry = DedupCacheEntry {
            key,
            used_verts: self.used_verts.clone(),
            remapped: self.dedup_remapped.clone(),
            token: self.dedup_token,
            last_use: 0,
        };
        self.dedup_cache.insert(entry, &self.buffers);
    }

    /// Maps this draw's indices onto unique vertices so a shared mesh shades each one once.
    /// `None` means the direct path, which shades every index occurrence.
    #[inline(never)]
    pub(super) fn build_dedup(
        &mut self,
        indices: &[u32],
        key: Option<IndexSlice>,
    ) -> Option<Dedup> {
        if indices.len() < 32 {
            return None;
        }
        if let Some(key) = key {
            if self.try_dedup_cache_hit(key, indices.len()) {
                return Some(Dedup::Dense);
            }
        }
        if self.dedup_cache_valid {
            let same_key = key.is_some_and(|key| self.dedup_cache_key == Some(key));
            let same_indices = same_key && self.dedup_cached_indices.len() == indices.len();
            // Only scan bytes when the cached input came from the same element buffer, so
            // alternating chunks pay no index comparison on a keyed miss.
            let same_buffer = key.is_some_and(|key| {
                self.dedup_cache_key
                    .is_some_and(|cached| cached.source.buffer == key.source.buffer)
            });
            let compare = !same_key && (key.is_none() || same_buffer);
            let matched = same_indices
                || (compare && {
                    #[cfg(test)]
                    {
                        self.index_matches += 1;
                    }
                    Self::indices_match(self.dedup_cached_indices.as_slice(), indices)
                });
            if matched {
                if let Some(key) = key {
                    let changed = self.dedup_cache_key != Some(key);
                    self.dedup_cache_key = Some(key);
                    if changed {
                        self.store_dedup_entry(key);
                    }
                }
                return Some(Dedup::Dense);
            }
        }
        let first = indices.first().copied().unwrap_or(0);
        let mut min_idx = u32::MAX;
        let mut max_idx = 0u32;
        let mut sequential = true;
        for (position, &index) in indices.iter().enumerate() {
            min_idx = min_idx.min(index);
            max_idx = max_idx.max(index);
            sequential &= index == first.wrapping_add(position as u32);
        }
        // Sequential indices come from `drawArrays`, which shares no vertex to reuse.
        if sequential {
            return None;
        }
        let span = ((max_idx.wrapping_sub(min_idx)) as usize).saturating_add(1);
        if span < indices.len() && span <= 65_536 {
            self.dedup_cache_valid = false;
            self.dedup_cache_key = None;
            if self.remap.len() < span {
                self.remap.resize(span, u32::MAX);
            }
            if self.remap_stamp.len() < span {
                self.remap_stamp.resize(span, 0);
            }
            let gen = self.next_dedup_gen();
            let stamps = self.remap_stamp.get_mut(..span)?;
            let remap = self.remap.get_mut(..span)?;
            self.used_verts.clear();
            self.dedup_remapped.clear();
            self.dedup_remapped.reserve(indices.len());
            let used = &mut self.used_verts;
            let remapped = &mut self.dedup_remapped;
            let max_slot = span.saturating_sub(1);
            for &index in indices {
                // `min_idx` and `max_idx` bound every slot in `0..span`.
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(max_slot);
                let stamp = stamps.get_mut(slot)?;
                if *stamp != gen {
                    *stamp = gen;
                    let dst = remap.get_mut(slot)?;
                    *dst = used.len() as u32;
                    used.push(index);
                }
                let &mapped = remap.get(slot)?;
                remapped.push(mapped);
            }
            self.dedup_token = u64::from(gen);
            if indices.len() <= MAX_DEDUP_CACHE_INDICES {
                self.dedup_cached_indices.clear();
                self.dedup_cached_indices.extend_from_slice(indices);
                self.dedup_cache_valid = true;
                self.dedup_cache_key = key;
                if let Some(key) = key {
                    self.store_dedup_entry(key);
                }
            } else {
                self.dedup_cached_indices.clear();
                self.dedup_cache_key = None;
            }
            return Some(Dedup::Dense);
        }
        self.dedup_cache_valid = false;
        self.dedup_cached_indices.clear();
        self.dedup_cache_key = None;
        let sparse = self.dedup_sparse(indices);
        self.dedup_token = u64::from(self.dedup_gen);
        sparse
    }

    /// Dedups a high-span index list through a reusable open-addressed table, so a chunk of a
    /// 300k-index mesh still shades each shared vertex once instead of once per triangle.
    #[inline(never)]
    pub(super) fn dedup_sparse(&mut self, indices: &[u32]) -> Option<Dedup> {
        let table = (indices.len() * 2).next_power_of_two().clamp(64, 65_536);
        let mask = table.saturating_sub(1);
        if self.dedup_keys.len() < table {
            self.dedup_keys.resize(table, u32::MAX);
            self.dedup_vals.resize(table, u32::MAX);
            self.dedup_stamp.resize(table, 0);
        }
        let gen = self.next_dedup_gen();
        let keys = self.dedup_keys.get_mut(..table)?;
        let vals = self.dedup_vals.get_mut(..table)?;
        let stamps = self.dedup_stamp.get_mut(..table)?;
        self.dedup_remapped.clear();
        self.used_verts.clear();
        self.dedup_remapped.reserve(indices.len());
        let remapped = &mut self.dedup_remapped;
        let used = &mut self.used_verts;
        for &index in indices {
            // `u32::MAX` is the empty marker, so an out-of-range index is never shared.
            if index == u32::MAX {
                remapped.push(used.len() as u32);
                used.push(index);
                continue;
            }
            let start = (index.wrapping_mul(0x9E37_79B1) as usize) & mask;
            let mut inserted = false;
            for probe in 0..table {
                let slot = start.wrapping_add(probe) & mask;
                let occupied = stamps.get(slot) == Some(&gen);
                if occupied && keys.get(slot) == Some(&index) {
                    remapped.push(vals.get(slot).copied().unwrap_or(0));
                    inserted = true;
                    break;
                }
                if !occupied {
                    let unique = used.len() as u32;
                    if let Some(stamp) = stamps.get_mut(slot) {
                        *stamp = gen;
                    }
                    if let Some(key) = keys.get_mut(slot) {
                        *key = index;
                    }
                    if let Some(val) = vals.get_mut(slot) {
                        *val = unique;
                    }
                    used.push(index);
                    remapped.push(unique);
                    inserted = true;
                    break;
                }
            }
            // A full table cannot map this index, so the draw keeps the direct path.
            if !inserted {
                return None;
            }
        }
        // Fewer than 10% shared vertices (unshared triangles) makes the table a net loss.
        if used.len() * 10 >= indices.len() * 9 {
            return None;
        }
        Some(Dedup::Sparse)
    }

    /// Copies `group` instances of a dense deduped vertex list at a fixed clip stride.
    #[cfg(test)]
    pub(super) fn expand_dense_stride<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        // Draw caps bound the expanded vertex count, so this reservation is exact.
        out.reserve(group.saturating_mul(indices.len()).saturating_mul(STRIDE));
        let last_slot = remap.len().saturating_sub(1);
        for instance in 0..group {
            let base = instance * unique_len;
            for &index in indices {
                // `build_dedup` fills every slot in this draw's span before expansion.
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
                let mapped = remap.get(slot).copied().unwrap_or(0) as usize;
                let start = (base + mapped) * STRIDE;
                if let Some(vertex) = flat.get(start..start + STRIDE) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Dense unique-vertex slot for one index.
    #[cfg(test)]
    #[inline]
    pub(super) fn dense_vertex_slot(
        index: u32,
        min_idx: u32,
        last_slot: usize,
        remap: &[u32],
    ) -> usize {
        let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
        remap.get(slot).copied().unwrap_or(0) as usize
    }

    /// Copies `group` instances of the dense deduped list, dropping rejected triangles.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn expand_dense_stride_culled<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
        state: &DrawState,
        height: f32,
        codes: &[u8],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        let tri_len = (indices.len() / 3) * 3;
        let tri_indices = indices.get(..tri_len).unwrap_or(indices);
        out.reserve(group.saturating_mul(tri_len).saturating_mul(STRIDE));
        let last_slot = remap.len().saturating_sub(1);
        // Whole rows, so every vertex copy is one fixed-size block move rather than a memcpy.
        let (rows, _) = flat.as_chunks::<STRIDE>();
        for instance in 0..group {
            let base = instance * unique_len;
            for tri in tri_indices.chunks_exact(3) {
                let Some(&[i0, i1, i2]) = tri.first_chunk::<3>() else {
                    continue;
                };
                let s0 = base + Self::dense_vertex_slot(i0, min_idx, last_slot, remap);
                let s1 = base + Self::dense_vertex_slot(i1, min_idx, last_slot, remap);
                let s2 = base + Self::dense_vertex_slot(i2, min_idx, last_slot, remap);
                let (Some(v0), Some(v1), Some(v2)) = (rows.get(s0), rows.get(s1), rows.get(s2))
                else {
                    continue;
                };
                let c0 = codes
                    .get(s0)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v0));
                let c1 = codes
                    .get(s1)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v1));
                let c2 = codes
                    .get(s2)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v2));
                if triangle_rejected_codes(
                    state,
                    height,
                    flat,
                    s0 * STRIDE,
                    s1 * STRIDE,
                    s2 * STRIDE,
                    c0,
                    c1,
                    c2,
                ) {
                    continue;
                }
                out.extend_from_slice(v0);
                out.extend_from_slice(v1);
                out.extend_from_slice(v2);
            }
        }
    }

    /// Copies `group` instances of the deduped vertex list into `clip_verts`, following `slots`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn expand_dense_vertices(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        stride: usize,
        unique_len: usize,
        group: usize,
        indices: &[u32],
        remap: &[u32],
        min_idx: u32,
        cull: TriangleCull<'_>,
        outcodes: Option<&[u8]>,
    ) {
        if stride == 0 || group == 0 || unique_len == 0 || indices.is_empty() || remap.is_empty() {
            return;
        }
        if matches!(cull, TriangleCull::RejectAll) {
            return;
        }
        if let TriangleCull::Test { state, height } = cull {
            let needed = group.saturating_mul(unique_len);
            let fallback;
            let codes: &[u8] = match outcodes {
                Some(codes) if codes.len() >= needed => codes,
                _ => {
                    let mut built = vec![0u8; needed];
                    for instance in 0..group {
                        let base = instance * unique_len;
                        let end = base.saturating_add(unique_len);
                        if let Some(dst) = built.get_mut(base..end) {
                            fill_vertex_outcodes(unique_verts.flat(), base, stride, dst);
                        }
                    }
                    fallback = built;
                    &fallback
                }
            };
            macro_rules! dense_culled {
                ($($stride:literal),*) => {
                    match stride {
                        $($stride => {
                            Self::expand_dense_stride_culled::<$stride>(
                                clip_verts, unique_verts, unique_len, group, indices, remap,
                                min_idx, state, height, codes,
                            );
                            return;
                        })*
                        _ => {}
                    }
                };
            }
            dense_culled!(5, 6, 7, 8, 9, 10, 11, 12);
            let flat = unique_verts.flat();
            let out = clip_verts.flat_mut();
            let tri_len = (indices.len() / 3) * 3;
            let tri_indices = indices.get(..tri_len).unwrap_or(indices);
            out.reserve(group.saturating_mul(tri_len).saturating_mul(stride));
            let last_slot = remap.len().saturating_sub(1);
            for instance in 0..group {
                let base = instance * unique_len;
                for tri in tri_indices.chunks_exact(3) {
                    let Some(&[i0, i1, i2]) = tri.first_chunk::<3>() else {
                        continue;
                    };
                    let m0 = Self::dense_vertex_slot(i0, min_idx, last_slot, remap);
                    let m1 = Self::dense_vertex_slot(i1, min_idx, last_slot, remap);
                    let m2 = Self::dense_vertex_slot(i2, min_idx, last_slot, remap);
                    let s0 = (base + m0) * stride;
                    let s1 = (base + m1) * stride;
                    let s2 = (base + m2) * stride;
                    let Some(v0) = flat.get(s0..s0 + stride) else {
                        continue;
                    };
                    let Some(v1) = flat.get(s1..s1 + stride) else {
                        continue;
                    };
                    let Some(v2) = flat.get(s2..s2 + stride) else {
                        continue;
                    };
                    let c0 = codes
                        .get(base + m0)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, s0));
                    let c1 = codes
                        .get(base + m1)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, s1));
                    let c2 = codes
                        .get(base + m2)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, s2));
                    if triangle_rejected_codes(state, height, flat, s0, s1, s2, c0, c1, c2) {
                        continue;
                    }
                    out.extend_from_slice(v0);
                    out.extend_from_slice(v1);
                    out.extend_from_slice(v2);
                }
            }
            return;
        }
        macro_rules! dense {
            ($($stride:literal),*) => {
                match stride {
                    $($stride => {
                        Self::expand_dense_stride::<$stride>(
                            clip_verts, unique_verts, unique_len, group, indices, remap, min_idx,
                        );
                        return;
                    })*
                    _ => {}
                }
            };
        }
        dense!(5, 6, 7, 8, 9, 10, 11, 12);
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        out.reserve(group.saturating_mul(indices.len()).saturating_mul(stride));
        let last_slot = remap.len().saturating_sub(1);
        for instance in 0..group {
            let base = instance * unique_len;
            for &index in indices {
                let slot = ((index.wrapping_sub(min_idx)) as usize).min(last_slot);
                let mapped = remap.get(slot).copied().unwrap_or(0) as usize;
                let start = (base + mapped) * stride;
                if let Some(vertex) = flat.get(start..start + stride) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Copies `group` instances of a high-span deduped vertex list at a fixed clip stride.
    pub(super) fn expand_sparse_stride<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        slots: &[u32],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        // Draw caps bound the expanded vertex count, so this reservation is exact.
        out.reserve(group.saturating_mul(slots.len()).saturating_mul(STRIDE));
        for instance in 0..group {
            let base = instance * unique_len;
            for &slot in slots {
                // `build_dedup` yields slots below `unique_len` and the caps bound the sum.
                let start = (base + slot as usize) * STRIDE;
                if let Some(vertex) = flat.get(start..start + STRIDE) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Copies `group` instances of the sparse deduped list, dropping rejected triangles.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn expand_sparse_stride_culled<const STRIDE: usize>(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        unique_len: usize,
        group: usize,
        slots: &[u32],
        state: &DrawState,
        height: f32,
        codes: &[u8],
    ) {
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        let tri_len = (slots.len() / 3) * 3;
        let tri_slots = slots.get(..tri_len).unwrap_or(slots);
        out.reserve(group.saturating_mul(tri_len).saturating_mul(STRIDE));
        // Whole rows, so every vertex copy is one fixed-size block move rather than a memcpy.
        let (rows, _) = flat.as_chunks::<STRIDE>();
        for instance in 0..group {
            let base = instance * unique_len;
            for tri in tri_slots.chunks_exact(3) {
                let Some(&[s0, s1, s2]) = tri.first_chunk::<3>() else {
                    continue;
                };
                let at0 = base + s0 as usize;
                let at1 = base + s1 as usize;
                let at2 = base + s2 as usize;
                let (Some(v0), Some(v1), Some(v2)) = (rows.get(at0), rows.get(at1), rows.get(at2))
                else {
                    continue;
                };
                let c0 = codes
                    .get(at0)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v0));
                let c1 = codes
                    .get(at1)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v1));
                let c2 = codes
                    .get(at2)
                    .copied()
                    .unwrap_or_else(|| clip_outcode_row(v2));
                if triangle_rejected_codes(
                    state,
                    height,
                    flat,
                    at0 * STRIDE,
                    at1 * STRIDE,
                    at2 * STRIDE,
                    c0,
                    c1,
                    c2,
                ) {
                    continue;
                }
                out.extend_from_slice(v0);
                out.extend_from_slice(v1);
                out.extend_from_slice(v2);
            }
        }
    }

    /// Copies `group` instances of the high-span deduped vertex list into `clip_verts`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn expand_sparse_vertices(
        clip_verts: &mut ClipVerts,
        unique_verts: &ClipVerts,
        stride: usize,
        unique_len: usize,
        group: usize,
        slots: &[u32],
        cull: TriangleCull<'_>,
        outcodes: Option<&[u8]>,
    ) {
        if stride == 0 || group == 0 || unique_len == 0 || slots.is_empty() {
            return;
        }
        if matches!(cull, TriangleCull::RejectAll) {
            return;
        }
        if let TriangleCull::Test { state, height } = cull {
            let needed = group.saturating_mul(unique_len);
            let fallback;
            let codes: &[u8] = match outcodes {
                Some(codes) if codes.len() >= needed => codes,
                _ => {
                    let mut built = vec![0u8; needed];
                    for instance in 0..group {
                        let base = instance * unique_len;
                        let end = base.saturating_add(unique_len);
                        if let Some(dst) = built.get_mut(base..end) {
                            fill_vertex_outcodes(unique_verts.flat(), base, stride, dst);
                        }
                    }
                    fallback = built;
                    &fallback
                }
            };
            macro_rules! sparse_culled {
                ($($stride:literal),*) => {
                    match stride {
                        $($stride => {
                            Self::expand_sparse_stride_culled::<$stride>(
                                clip_verts, unique_verts, unique_len, group, slots, state, height,
                                codes,
                            );
                            return;
                        })*
                        _ => {}
                    }
                };
            }
            sparse_culled!(5, 6, 7, 8, 9, 10, 11, 12);
            let flat = unique_verts.flat();
            let out = clip_verts.flat_mut();
            let tri_len = (slots.len() / 3) * 3;
            let tri_slots = slots.get(..tri_len).unwrap_or(slots);
            out.reserve(group.saturating_mul(tri_len).saturating_mul(stride));
            for instance in 0..group {
                let base = instance * unique_len;
                for tri in tri_slots.chunks_exact(3) {
                    let Some(&[s0, s1, s2]) = tri.first_chunk::<3>() else {
                        continue;
                    };
                    let at0 = (base + s0 as usize) * stride;
                    let at1 = (base + s1 as usize) * stride;
                    let at2 = (base + s2 as usize) * stride;
                    let Some(v0) = flat.get(at0..at0 + stride) else {
                        continue;
                    };
                    let Some(v1) = flat.get(at1..at1 + stride) else {
                        continue;
                    };
                    let Some(v2) = flat.get(at2..at2 + stride) else {
                        continue;
                    };
                    let c0 = codes
                        .get(base + s0 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at0));
                    let c1 = codes
                        .get(base + s1 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at1));
                    let c2 = codes
                        .get(base + s2 as usize)
                        .copied()
                        .unwrap_or_else(|| clip_outcode_at(flat, at2));
                    if triangle_rejected_codes(state, height, flat, at0, at1, at2, c0, c1, c2) {
                        continue;
                    }
                    out.extend_from_slice(v0);
                    out.extend_from_slice(v1);
                    out.extend_from_slice(v2);
                }
            }
            return;
        }
        macro_rules! sparse {
            ($($stride:literal),*) => {
                match stride {
                    $($stride => {
                        Self::expand_sparse_stride::<$stride>(
                            clip_verts, unique_verts, unique_len, group, slots,
                        );
                        return;
                    })*
                    _ => {}
                }
            };
        }
        sparse!(5, 6, 7, 8, 9, 10, 11, 12);
        let flat = unique_verts.flat();
        let out = clip_verts.flat_mut();
        out.reserve(group.saturating_mul(slots.len()).saturating_mul(stride));
        for instance in 0..group {
            let base = instance * unique_len;
            for &slot in slots {
                let start = (base + slot as usize) * stride;
                if let Some(vertex) = flat.get(start..start + stride) {
                    out.extend_from_slice(vertex);
                }
            }
        }
    }

    /// Identity of a draw's vertex stream and VAO layout, cheap enough to check before
    /// hashing indices and uniforms.
    pub(super) fn clip_probe_id(
        bound_vao: u32,
        vao: &VertexArray,
        primitive: PrimitiveMode,
        index_len: usize,
        base_instance: u32,
        first_index: u32,
        sequential: bool,
    ) -> u64 {
        let mut id = FNV_OFFSET_BASIS;
        id = (id ^ bound_vao as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ primitive as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ base_instance as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ index_len as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ first_index as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ u64::from(sequential)).wrapping_mul(FNV_PRIME);
        id = (id ^ vao.element_buffer as u64).wrapping_mul(FNV_PRIME);
        id = (id ^ vao.layout_gen).wrapping_mul(FNV_PRIME);
        for attrib in &vao.attribs {
            if attrib.enabled {
                id = (id ^ attrib.buffer as u64).wrapping_mul(FNV_PRIME);
            }
        }
        id
    }

    /// Buffer-version fingerprint of a draw's vertex stream.
    pub(super) fn clip_probe_sig(vao: &VertexArray, buffers: &IdMap<BufferObject>) -> u64 {
        let mut sig = FNV_OFFSET_BASIS;
        let element_version = if vao.element_buffer == 0 {
            0
        } else {
            buffers
                .get(&vao.element_buffer)
                .map_or(0, |buffer| buffer.version)
        };
        sig = (sig ^ element_version).wrapping_mul(FNV_PRIME);
        for attrib in &vao.attribs {
            if !attrib.enabled {
                continue;
            }
            let version = if attrib.buffer == 0 {
                0
            } else {
                buffers
                    .get(&attrib.buffer)
                    .map_or(0, |buffer| buffer.version)
            };
            sig = (sig ^ version).wrapping_mul(FNV_PRIME);
        }
        sig
    }

    /// 128-bit `StaticClipCache` key over every input that determines a draw's vertex
    /// output, or `None` when the draw must shade. Textures, instancing, and oversized
    /// streams stay on the direct path, and consecutive buffer rewrites stop caching.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn clip_cache_key(
        &mut self,
        pid: u32,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        varying_slots: usize,
        sequential: bool,
        indices_gen: Option<u64>,
    ) -> Option<u128> {
        if instance_count != 1 || self.max_memory_bytes < CLIP_CACHE_MAX_BYTES {
            return None;
        }
        let stride = CLIP_HEADER_FLOATS + varying_slots.min(MAX_VARYING_SLOTS);
        let clip_bytes = indices
            .len()
            .saturating_mul(stride)
            .saturating_mul(size_of::<f32>());
        if clip_bytes > CLIP_CACHE_MAX_ENTRY_BYTES {
            return None;
        }
        let link_gen = self.program_link_gen;
        let buf_gen = self.next_buffer_version;
        let program = self.programs.get_mut(&pid)?;
        if !program.vs_sampler_slots.is_empty() {
            return None;
        }
        let vao = self.vaos.get(&self.bound_vao)?;
        let first_index = indices.first().copied().unwrap_or(0);
        let probe_id = Self::clip_probe_id(
            self.bound_vao,
            vao,
            primitive,
            indices.len(),
            base_instance,
            first_index,
            sequential,
        );
        let allow = if program.clip_probe_valid && program.clip_probe_id == probe_id {
            if program.clip_probe_buf_gen == buf_gen {
                program.clip_probe_changed = false;
                true
            } else {
                let probe_sig = Self::clip_probe_sig(vao, &self.buffers);
                program.clip_probe_buf_gen = buf_gen;
                if program.clip_probe_sig == probe_sig {
                    program.clip_probe_changed = false;
                    true
                } else {
                    program.clip_probe_sig = probe_sig;
                    let allow = !program.clip_probe_changed;
                    program.clip_probe_changed = true;
                    allow
                }
            }
        } else {
            let probe_sig = Self::clip_probe_sig(vao, &self.buffers);
            program.clip_probe_valid = true;
            program.clip_probe_id = probe_id;
            program.clip_probe_sig = probe_sig;
            program.clip_probe_buf_gen = buf_gen;
            program.clip_probe_changed = false;
            true
        };
        if !allow {
            return None;
        }
        let probe_sig = program.clip_probe_sig;
        if let Some(gen) = indices_gen {
            if program.clip_key_valid
                && program.clip_key_probe_id == probe_id
                && program.clip_key_probe_sig == probe_sig
                && program.clip_key_uniform_gen == program.vs_uniform_gen
                && program.clip_key_link_gen == link_gen
                && program.clip_key_indices_gen == gen
            {
                return Some(program.clip_key);
            }
        }
        let mut key = ClipKey::new();
        key.write_u32(pid);
        key.write_u64(link_gen);
        key.write_u64(program.vs_uniform_gen);
        key.write_u64(stride as u64);
        key.write_u32(primitive as u32);
        key.write_u32(base_instance);
        // A sequential draw's indices are `first..first + len`, so two writes identify them.
        if sequential {
            key.write_u64(SEQ_INDICES_TAG);
            key.write_u32(first_index);
            key.write_u32(indices.len() as u32);
        } else {
            // The resolved indices already encode mode, first, count, and index type/offset.
            key.write_u32s(indices);
        }
        // The synced stage uniforms already include every UBO the VS reads.
        key.write_f32s(&program.vs_uniforms);
        for (loc, attrib) in vao.attribs.iter().enumerate() {
            if attrib.enabled {
                key.write_u64(1);
                let size_ty = (attrib.size as u32 as u64) | ((attrib.ty as u64) << 32);
                key.write_u64(size_ty);
                let flags_stride = u64::from(attrib.normalized)
                    | (u64::from(attrib.integer) << 1)
                    | ((attrib.stride as u32 as u64) << 32);
                key.write_u64(flags_stride);
                key.write_u64(attrib.offset as u64);
                let divisor_buffer = attrib.divisor as u64 | ((attrib.buffer as u64) << 32);
                key.write_u64(divisor_buffer);
                let version = if attrib.buffer == 0 {
                    0
                } else {
                    self.buffers
                        .get(&attrib.buffer)
                        .map_or(0, |buffer| buffer.version)
                };
                key.write_u64(version);
            } else {
                key.write_u64(0);
                let generic = self
                    .generic_attribs
                    .get(loc)
                    .copied()
                    .unwrap_or(VertexAttrib::DEFAULT.generic);
                let lo = generic[0].to_bits() as u64 | ((generic[1].to_bits() as u64) << 32);
                let hi = generic[2].to_bits() as u64 | ((generic[3].to_bits() as u64) << 32);
                key.write_u64(lo);
                key.write_u64(hi);
            }
        }
        key.write_u32(vao.element_buffer);
        let element_version = if vao.element_buffer == 0 {
            0
        } else {
            self.buffers
                .get(&vao.element_buffer)
                .map_or(0, |b| b.version)
        };
        key.write_u64(element_version);
        let key = key.finish();
        if let Some(gen) = indices_gen {
            program.clip_key_valid = true;
            program.clip_key = key;
            program.clip_key_probe_id = probe_id;
            program.clip_key_probe_sig = probe_sig;
            program.clip_key_uniform_gen = program.vs_uniform_gen;
            program.clip_key_link_gen = link_gen;
            program.clip_key_indices_gen = gen;
        } else {
            program.clip_key_valid = false;
        }
        Some(key)
    }

    /// Selects the fragment specialization for the current `fs_uniforms`, compiling and caching
    /// one on a miss. A full cache evicts its oldest entry, so a varying uniform still refreshes
    /// the folded stage instead of falling back to the unspecialized one.
    #[inline(never)]
    pub(super) fn select_fs_variant(&mut self, pid: u32) -> Option<usize> {
        // Helpers below keep the large stage structs on the heap rather than this frame.
        // (See `build_specialized_variant`.)
        // `branch_uniform_slots` reports at most this many slots, so the key fits on the stack.
        const MAX_FS_SPEC_SLOTS: usize = 8;
        let program = self.programs.get(&pid)?;
        if program.fs_branch_slots.is_empty() {
            return None;
        }
        let mut key = [0u32; MAX_FS_SPEC_SLOTS];
        for (entry, &slot) in key.iter_mut().zip(program.fs_branch_slots.iter()) {
            *entry = program
                .fs_uniforms
                .get(slot as usize)
                .copied()
                .unwrap_or(0.0)
                .to_bits();
        }
        let key = &key[..program.fs_branch_slots.len()];
        if let Some(index) = program
            .fs_spec_cache
            .iter()
            .position(|v| v.key.as_ref() == key)
        {
            return Some(index);
        }
        let source = program.fs_spec_source.as_deref()?;
        let base = program.compiled.as_ref()?;
        let known: Vec<(u32, f32)> = program
            .fs_branch_slots
            .iter()
            .zip(key)
            .map(|(&slot, &bits)| (slot, f32::from_bits(bits)))
            .collect();
        let (specialized, fast_kernel) = Self::build_specialized_variant(source, &known, base)?;
        let variant = FsSpecVariant {
            key: key.to_vec().into_boxed_slice(),
            program: specialized,
            fast_kernel,
        };
        let old = program_bytes(program);
        let (index, new) = {
            let program = self.programs.get_mut(&pid)?;
            let evicted = if program.fs_spec_cache.len() >= MAX_FS_SPEC_VARIANTS {
                Some(program.fs_spec_cache.remove(0))
            } else {
                None
            };
            program.fs_spec_cache.push(variant);
            let new = program_bytes(program);
            // Price the variant against the live budget; a context that cannot afford it keeps
            // the unspecialized stage rather than overshooting `max_memory_bytes`.
            if self.memory_bytes.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
                program.fs_spec_cache.pop();
                if let Some(evicted) = evicted {
                    program.fs_spec_cache.insert(0, evicted);
                }
                return None;
            }
            (program.fs_spec_cache.len() - 1, new)
        };
        self.adjust_memory(old, new);
        Some(index)
    }

    /// Specializes the fragment stage and recognizes its kernel into boxed heap values.
    #[inline(never)]
    pub(super) fn build_specialized_variant(
        source: &RawShader,
        known: &[(u32, f32)],
        base: &CompiledProgram,
    ) -> Option<(Box<CompiledProgram>, Option<Box<NativeFragKernel>>)> {
        let fs = opt::specialize_uniforms(source, known).ok()?;
        let mut specialized = Box::new(CompiledProgram {
            fs,
            vs: base.vs.clone(),
            attributes: base.attributes.clone(),
            uniforms: base.uniforms.clone(),
            varyings: base.varyings.clone(),
            total_varying_slots: base.total_varying_slots,
            vs_uniform_f32s: base.vs_uniform_f32s,
            fs_uniform_f32s: base.fs_uniform_f32s,
            flat_varying_mask: base.flat_varying_mask,
        });
        // `link_program` recognizes before compaction, so a kernel still sees the wide op stream.
        let fast_kernel = boxed_fast_kernel(&specialized);
        specialized.fs.compact_for_program();
        Some((specialized, fast_kernel))
    }

    /// Builds one stage's bound sampler set into caller storage, with no draw-time allocation.
    #[inline(never)]
    pub(super) fn build_sampler_set<'a>(
        sources: &SamplerSources<'a>,
        slots: &[u8],
        targets: &[TextureTarget],
        units: &[u32; MAX_SAMPLERS],
    ) -> BoundSamplers<'a> {
        let mut set = BoundSamplers::new();
        sources.bind_stage(slots, targets, units, &mut set);
        set
    }

    /// Dirty bits of `fbo_id` whose attached textures the program's samplers read.
    pub(super) fn dirty_sampler_mask_for_fbo(&self, fbo_id: u32, pid: u32) -> u8 {
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            return 0;
        };
        if fbo.fbo_dirty_mask == 0 {
            return 0;
        }
        let Some(program) = self.programs.get(&pid) else {
            return 0;
        };
        if program.vs_sampler_slots.is_empty() && program.fs_sampler_slots.is_empty() {
            return 0;
        }
        let sources = SamplerSources {
            textures: &self.textures,
            samplers: &self.samplers,
            bound_2d: &self.bound_textures,
            bound_cube: &self.bound_textures_cube,
            bound_array: &self.bound_textures_array,
            bound_3d: &self.bound_textures_3d,
            bound_sampler: &self.bound_samplers,
            nearest_mips: self.quality.bilinear_mipmaps,
            webgl2: self.api == GlApi::WebGl2,
            api: self.api,
            oes_texture_float_linear: self.enabled_extensions.oes_texture_float_linear,
            oes_texture_half_float_linear: self.enabled_extensions.oes_texture_half_float_linear,
        };
        let mut mask = 0u8;
        for (slots, targets, units) in [
            (
                &program.vs_sampler_slots,
                &program.vs_sampler_targets,
                &program.vs_sampler_units,
            ),
            (
                &program.fs_sampler_slots,
                &program.fs_sampler_targets,
                &program.fs_sampler_units,
            ),
        ] {
            for (index, &slot) in slots.iter().enumerate() {
                let Some(&unit_value) = units.get(slot as usize) else {
                    continue;
                };
                let unit = unit_value as usize;
                if unit >= MAX_TEXTURE_UNITS {
                    continue;
                }
                let target = targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
                let texture_id = sources.binding(target, unit);
                if texture_id != 0 {
                    mask |= Self::dirty_attachment_mask_for_texture(fbo, texture_id);
                    if mask == fbo.fbo_dirty_mask {
                        return mask;
                    }
                }
            }
        }
        mask
    }

    /// Syncs the dirty attachments of every FBO whose textures this draw's stages sample.
    #[inline(never)]
    pub(super) fn sync_fbo_sampler_dependencies(&mut self, pid: u32) {
        if self.dirty_fbos.is_empty() {
            return;
        }
        let mut index = 0;
        while index < self.dirty_fbos.len() {
            let fbo_id = self.dirty_fbos[index];
            let mask = self.dirty_sampler_mask_for_fbo(fbo_id, pid);
            if mask != 0 {
                let before_len = self.dirty_fbos.len();
                self.sync_fbo_mask(fbo_id, mask);
                if self.dirty_fbos.len() == before_len {
                    index += 1;
                }
            } else {
                index += 1;
            }
        }
    }

    /// Texture ids bound to the program's active sampler slots, for feedback-loop checks.
    pub(super) fn sampled_texture_ids(&self, pid: u32, out: &mut [u32; MAX_SAMPLERS * 2]) -> usize {
        let Some(program) = self.programs.get(&pid) else {
            return 0;
        };
        let sources = SamplerSources {
            textures: &self.textures,
            samplers: &self.samplers,
            bound_2d: &self.bound_textures,
            bound_cube: &self.bound_textures_cube,
            bound_array: &self.bound_textures_array,
            bound_3d: &self.bound_textures_3d,
            bound_sampler: &self.bound_samplers,
            nearest_mips: self.quality.bilinear_mipmaps,
            webgl2: self.api == GlApi::WebGl2,
            api: self.api,
            oes_texture_float_linear: self.enabled_extensions.oes_texture_float_linear,
            oes_texture_half_float_linear: self.enabled_extensions.oes_texture_half_float_linear,
        };
        let mut count = 0usize;
        for (slots, targets, units) in [
            (
                &program.vs_sampler_slots,
                &program.vs_sampler_targets,
                &program.vs_sampler_units,
            ),
            (
                &program.fs_sampler_slots,
                &program.fs_sampler_targets,
                &program.fs_sampler_units,
            ),
        ] {
            for (index, &slot) in slots.iter().enumerate() {
                let Some(&unit_value) = units.get(slot as usize) else {
                    continue;
                };
                let unit = unit_value as usize;
                if unit >= MAX_TEXTURE_UNITS {
                    continue;
                }
                let target = targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
                let texture_id = sources.binding(target, unit);
                if texture_id != 0 && !out[..count].contains(&texture_id) && count < out.len() {
                    out[count] = texture_id;
                    count += 1;
                }
            }
        }
        count
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn draw_indices(
        &mut self,
        primitive: PrimitiveMode,
        indices: &[u32],
        base_instance: u32,
        instance_count: u32,
        sequential: bool,
        dedup_key: Option<IndexSlice>,
    ) {
        if self.lost() {
            return;
        }
        let Some(pid) = self.current_program else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let (has_fs_branch, needs_ubo_sync, has_samplers, vs_block_reads, ubo_gen_before) = {
            let Some(program) = self.programs.get(&pid) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if !program.linked || program.compiled.is_none() {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            (
                !program.fs_branch_slots.is_empty(),
                program.slab.block_count() != 0
                    && program.ubo_sync_generation != self.ubo_generation,
                !program.fs_sampler_slots.is_empty() || !program.vs_sampler_slots.is_empty(),
                program.vs_reads_uniform_block,
                program.uniform_gen,
            )
        };
        let tf_capture = self.tf_capture_active();
        let discard = self.raster_discard_enabled();
        if discard && !tf_capture {
            return;
        }
        let batched = instance_count > 1
            && matches!(
                primitive,
                PrimitiveMode::Triangles | PrimitiveMode::Lines | PrimitiveMode::Points
            );
        let valid_len = match primitive {
            PrimitiveMode::Triangles => (indices.len() / 3) * 3,
            PrimitiveMode::Lines => (indices.len() / 2) * 2,
            _ => indices.len(),
        };
        if batched && valid_len == 0 {
            return;
        }
        // Trailing vertices that complete no primitive stay out of the shared batch.
        let indices: &[u32] = if batched {
            indices.get(..valid_len).unwrap_or(indices)
        } else {
            indices
        };
        let dedup_key = dedup_key.map(|key| IndexSlice {
            end: key.start + indices.len(),
            ..key
        });
        let dedup = if sequential || tf_capture {
            None
        } else {
            self.build_dedup(indices, dedup_key)
        };
        let indices_gen = if sequential {
            Some(0)
        } else if !tf_capture && matches!(dedup, Some(Dedup::Dense)) && self.dedup_cache_valid {
            Some(self.dedup_token)
        } else {
            None
        };
        SYNC_UNIFORM_BLOCKS[usize::from(needs_ubo_sync)](self, pid);
        // A block sync copies both stages' members; a program whose VS reads a block member
        // treats any changed block value as a vertex-uniform change.
        if needs_ubo_sync && vs_block_reads {
            if let Some(program) = self.programs.get_mut(&pid) {
                if program.uniform_gen != ubo_gen_before {
                    program.vs_uniform_gen = program.vs_uniform_gen.wrapping_add(1);
                }
            }
        }
        // Constant uniform gates are specialized once per distinct value set, so the draw below
        // runs the folded fragment stage without recompiling.
        let fs_variant = SELECT_FS_VARIANT[usize::from(has_fs_branch)](self, pid);
        let draw_fbo = self.bound_draw_fbo;
        if !self.dirty_fbos.is_empty() && has_samplers {
            self.sync_fbo_sampler_dependencies(pid);
        }
        self.refresh_draw_state();
        let msaa_samples = if draw_fbo == 0 {
            self.default_msaa_slices.len() as u32
        } else {
            self.bound_draw_samples().max(0) as u32
        };
        let coverage_enabled = self.is_enabled(constants::SAMPLE_COVERAGE);
        let a2c_enabled = self.is_enabled(constants::SAMPLE_ALPHA_TO_COVERAGE);
        let cov_mask = msaa::sample_coverage_mask(
            msaa_samples,
            coverage_enabled,
            self.sample_coverage_value,
            self.sample_coverage_invert,
        );
        let offsets = msaa::sample_offsets(msaa_samples);
        let vrs_viewport_ok =
            self.draw_state.viewport.w >= 128 && self.draw_state.viewport.h >= 128;
        // 2x2 VRS targets the presented default framebuffer; offscreen FBOs can be read back
        // or resampled verbatim in later passes where 2x2 shading blocks fail tight checks.
        let vrs_fbo_ok = draw_fbo == 0;
        let draw_height = if draw_fbo == 0 {
            self.default_target.height
        } else {
            self.framebuffers
                .get(&draw_fbo)
                .map_or(0, |fbo| fbo.target.height)
        };
        let (varying_slots, vs_uniform_gen, cache_stable) = {
            let Some(program) = self.programs.get(&pid) else {
                return;
            };
            let Some(compiled) = program.compiled.as_deref() else {
                return;
            };
            let vs_uniform_gen = program.vs_uniform_gen;
            (
                compiled.total_varying_slots as usize,
                vs_uniform_gen,
                program.clip_cache_gen == u64::MAX || program.clip_cache_gen == vs_uniform_gen,
            )
        };
        // A static draw's vertex output is reused verbatim when nothing it reads changed.
        // A uniform change makes every cached entry for this program unreachable, so skip
        // hashing and copying the stream while the draw's uniforms animate.
        let want_cache_key = cache_stable && instance_count == 1 && !tf_capture;
        let cache_key = CLIP_CACHE_KEY[usize::from(want_cache_key)](
            self,
            pid,
            primitive,
            indices,
            base_instance,
            instance_count,
            varying_slots,
            sequential,
            indices_gen,
        );
        let mut cache_hit = false;
        let mut cached_stream = None;
        if let Some(key) = cache_key {
            if let Some(index) = self.clip_cache.position(key) {
                let entry = &self.clip_cache.entries[index];
                debug_assert_eq!(entry.stride, CLIP_HEADER_FLOATS + varying_slots);
                debug_assert_eq!(entry.indices.len(), indices.len());
                let fast_raw = primitive != PrimitiveMode::Triangles
                    || entry.stride < CLIP_HEADER_FLOATS
                    || draw_height == 0
                    || ((entry.clip.len() / entry.stride).is_multiple_of(3)
                        && !entry.frustum_reject
                        && self.draw_state.cull_mode == CullMode::None
                        && self.draw_state.viewport.w > 0
                        && self.draw_state.viewport.h > 0);
                if fast_raw {
                    cached_stream = Some((index, CachedClipStream::Raw));
                } else {
                    let (index, stream, changed) =
                        self.clip_cache
                            .prepare_culled(index, &self.draw_state, draw_height);
                    if changed {
                        mirror_culled_scratch(
                            &mut self.clip_verts,
                            &self.clip_cache.entries[index],
                            stream,
                            varying_slots,
                        );
                    }
                    cached_stream = Some((index, stream));
                }
                cache_hit = true;
            }
        }
        #[cfg(test)]
        if cache_hit {
            self.clip_cache_hits += 1;
        }
        // Release stale shared float texture payloads before the draw mutates the FBO plane;
        // marking color planes dirty now keeps any later exit safe. Sampled textures stay
        // shared so feedback loops keep copy-on-write.
        let draw_color_mask = self.draw_color_dirty_mask(draw_fbo);
        let mut early_color_dirty = false;
        if draw_color_mask != 0 && self.fbo_has_shared_f32_attachment(draw_fbo, draw_color_mask) {
            let mut sampled = [0u32; MAX_SAMPLERS * 2];
            let sampled_count = self.sampled_texture_ids(pid, &mut sampled);
            if self.release_stale_fbo_shared_tex(
                draw_fbo,
                draw_color_mask,
                &sampled[..sampled_count],
            ) {
                self.mark_fbo_dirty_mask(draw_fbo, draw_color_mask);
                early_color_dirty = true;
            }
        }
        let Some(program) = self.programs.get(&pid) else {
            return;
        };
        let Some(compiled) = program.compiled.as_deref() else {
            return;
        };
        // Each stage reads its own slots, so a vertex and a fragment sampler on slot 0 stay
        // separate bindings instead of overwriting one shared slot.
        let sources = SamplerSources {
            textures: &self.textures,
            samplers: &self.samplers,
            bound_2d: &self.bound_textures,
            bound_cube: &self.bound_textures_cube,
            bound_array: &self.bound_textures_array,
            bound_3d: &self.bound_textures_3d,
            bound_sampler: &self.bound_samplers,
            nearest_mips: self.quality.bilinear_mipmaps,
            webgl2: self.api == GlApi::WebGl2,
            api: self.api,
            oes_texture_float_linear: self.enabled_extensions.oes_texture_float_linear,
            oes_texture_half_float_linear: self.enabled_extensions.oes_texture_half_float_linear,
        };
        let fs_storage;
        let fs_sampler_set: &BoundSamplers<'_> = if program.fs_sampler_slots.is_empty() {
            &NO_SAMPLERS
        } else {
            fs_storage = Self::build_sampler_set(
                &sources,
                &program.fs_sampler_slots,
                &program.fs_sampler_targets,
                &program.fs_sampler_units,
            );
            &fs_storage
        };
        let vs_storage;
        let vs_sampler_set: &BoundSamplers<'_> = if program.vs_sampler_slots.is_empty() {
            &NO_SAMPLERS
        } else {
            vs_storage = Self::build_sampler_set(
                &sources,
                &program.vs_sampler_slots,
                &program.vs_sampler_targets,
                &program.vs_sampler_units,
            );
            &vs_storage
        };
        let total_slots = vert_out::VARYING_BASE as usize + varying_slots;
        let vao = self.vaos.get(&self.bound_vao).unwrap_or(&EMPTY_VAO);
        let layout_key = AttributeLayoutKey {
            program: pid,
            link_gen: self.program_link_gen,
            vao: self.bound_vao,
            vao_layout_gen: vao.layout_gen,
        };
        let mut inst_attr_mask = 0u64;
        if !cache_hit {
            if self.attribute_layout_key == Some(layout_key) {
                inst_attr_mask = self.attribute_inst_mask;
            } else {
                self.active_locs.clear();
                // A `divisor > 0` attribute holds the same value for every vertex of one instance,
                // so its slots fold once per instance instead of once per vertex lane.
                for attrib in &compiled.attributes {
                    if attrib.builtin {
                        continue;
                    }
                    let cols = attribute_columns(attrib.ty);
                    let rows = attrib.ty.scalar_count().checked_div(cols).unwrap_or(0);
                    let base_slot = attrib.location * 4;
                    for col in 0..cols {
                        let slot = base_slot + (col * rows) as u32;
                        let location = attrib.location + col as u32;
                        self.active_locs.push((location, slot));
                        let per_instance = vao
                            .attribs
                            .get(location as usize)
                            .is_some_and(|attrib| attrib.enabled && attrib.divisor > 0);
                        if per_instance {
                            let bit = slot as usize;
                            let count = rows.min(MAX_ATTRIB_SLOTS.saturating_sub(bit));
                            if count > 0 {
                                let bits = if count >= 64 {
                                    u64::MAX
                                } else {
                                    (1u64 << count) - 1
                                };
                                inst_attr_mask |= bits << bit;
                            }
                        }
                    }
                }
                self.attribute_layout_key = Some(layout_key);
                self.attribute_inst_mask = inst_attr_mask;
            }
            if self.vs_outputs.len() != total_slots {
                self.vs_outputs.resize_with(total_slots, Lane16::zero);
            }
            // Fold the vertex stage's uniforms once per draw; a repeat draw reuses the plan,
            // and a stage the kernel declines leaves `None` so the batch runs the VM unchanged.
            match program.vs_fast.as_ref() {
                Some(kernel) => update_vs_plan(
                    &mut self.vs_plan,
                    &mut self.vs_scratch,
                    kernel,
                    &program.vs_uniforms,
                    pid,
                    program.vs_uniform_gen,
                    inst_attr_mask,
                ),
                None => self.vs_plan = None,
            }
            // `init_draw` only fills registers the draw-level ops never write, so consecutive
            // draws of one program with unchanged vertex uniforms can reuse its register file.
            // A folded plan never runs the VM, so its draws skip `init_draw` entirely.
            let draw_key = (pid, program.uniform_gen);
            let vs_ready = program.vs_setup_stable
                && self.last_vs_gen == (pid, program.vs_uniform_gen)
                && (program.vs_sampler_slots.is_empty() || self.last_vs_draw == draw_key);
            if self.vs_plan.is_none() && !vs_ready {
                self.vs_vm
                    .init_draw(&compiled.vs, &program.vs_uniforms, vs_sampler_set);
                self.last_vs_gen = (pid, program.vs_uniform_gen);
                self.last_vs_draw = draw_key;
            }
        }
        // Triangles, Lines and Points batch whole instances into one raster pass; connected
        // primitives draw per instance so separate instances never join up.
        let group_instances = if batched {
            self.instanced_batch_verts()
                .checked_div(valid_len)
                .unwrap_or(1)
                .max(1) as u32
        } else {
            1
        };
        let mut data_slices: [&[u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
        let (vertex_count, instance_attrib_count) = if cache_hit {
            (0, 0)
        } else if self.resolved_attribs_key == Some(layout_key) {
            if !Self::refresh_data_slices(&self.buffers, vao, &self.active_locs, &mut data_slices) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            self.resolved_attribs_counts
        } else {
            let integer_slots = {
                let mut mask = 0u64;
                for attrib in &compiled.attributes {
                    if attrib.builtin || Self::shader_attrib_class(attrib.ty) == AttribClass::Float
                    {
                        continue;
                    }
                    let start = attrib.vs_slot as usize;
                    let end = start.saturating_add(attrib.ty.scalar_count());
                    for bit in start..end.min(64) {
                        mask |= 1u64 << bit;
                    }
                }
                mask
            };
            let Some(counts) = Self::resolve_active_attribs(
                &self.buffers,
                &self.generic_attribs,
                &self.generic_classes,
                vao,
                &self.active_locs,
                integer_slots,
                self.per_vertex_attribs.as_mut(),
                self.per_instance_attribs.as_mut(),
                &mut data_slices,
            ) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            self.resolved_attribs_key = Some(layout_key);
            self.resolved_attribs_counts = counts;
            counts
        };
        let per_vertex = self.per_vertex_attribs.get(..vertex_count).unwrap_or(&[]);
        let per_instance = self
            .per_instance_attribs
            .get(..instance_attrib_count)
            .unwrap_or(&[]);
        let inputs: &mut [Lane16; MAX_ATTRIB_SLOTS] = match self.attrib_inputs.as_mut().try_into() {
            Ok(inputs) => inputs,
            Err(_) => return,
        };
        if !cache_hit {
            Self::splat_generic_attribs(per_vertex, inputs);
            Self::splat_generic_attribs(per_instance, inputs);
        }
        // Cache entries store the raw pre-cull stream, so only uncached draws fuse culling.
        let fuse_cull = primitive == PrimitiveMode::Triangles && cache_key.is_none() && !tf_capture;
        let (draw_program, draw_kernel) =
            match fs_variant.and_then(|i| program.fs_spec_cache.get(i)) {
                Some(variant) => (&*variant.program, variant.fast_kernel.as_deref()),
                None => (compiled, program.fast_kernel.as_deref()),
            };
        let mut draw_oom = false;
        let is_default = draw_fbo == 0;
        let base_state = self.draw_state;
        let state = &base_state;
        let mut need_default_resolve = false;
        if tf_capture {
            self.tf_staged_clip.clear();
            self.tf_staged_groups.clear();
        }
        if cache_hit {
            // A clip-cache hit replays one static instance from the stored stream.
            let (vertices, stride) = match cached_stream {
                Some((index, stream)) => match self.clip_cache.entries.get(index) {
                    Some(entry) => {
                        let vertices = match stream {
                            CachedClipStream::Raw => entry.clip.as_slice(),
                            CachedClipStream::Culled => {
                                entry.culled.as_deref().unwrap_or(entry.clip.as_slice())
                            }
                        };
                        (vertices, entry.stride)
                    }
                    None => (self.clip_verts.flat(), self.clip_verts.stride()),
                },
                None => (self.clip_verts.flat(), self.clip_verts.stride()),
            };
            if msaa_samples == 0 {
                let target: &mut RenderTarget = if is_default {
                    &mut self.default_target
                } else {
                    match self.framebuffers.get_mut(&draw_fbo) {
                        Some(fbo) => &mut fbo.target,
                        None => return,
                    }
                };
                let vrs_rgba8_ok = target
                    .colors
                    .iter()
                    .flatten()
                    .all(|plane| plane.as_f32_slice().is_none());
                self.rasterizer.set_vrs_2x2(
                    self.quality.vrs_2x2
                        && vrs_rgba8_ok
                        && vrs_fbo_ok
                        && vrs_viewport_ok
                        && target.width >= 128
                        && target.height >= 128,
                );
                self.rasterizer.set_vrs_nearest(
                    self.quality.vrs_nearest && target.width >= 512 && target.height >= 512,
                );
                self.rasterizer.draw_primitives_cached(
                    primitive,
                    vertices,
                    stride,
                    draw_program,
                    &program.fs_uniforms,
                    fs_sampler_set,
                    state,
                    target,
                    &mut self.fs_vm,
                    draw_kernel,
                );
                if self.rasterizer.last_draw_oom() {
                    draw_oom = true;
                }
                let passed_samples = target.samples_passed;
                if passed_samples && self.occlusion_query_active {
                    self.samples_passed_counter = 1;
                }
                if is_default {
                    self.dirty = true;
                }
            } else {
                for s in 0..msaa_samples as usize {
                    if (cov_mask >> s) & 1 == 0 {
                        continue;
                    }
                    let mut slice_state = base_state;
                    slice_state.sample_offset = offsets.get(s).copied().unwrap_or([0.0, 0.0]);
                    slice_state.alpha_to_coverage_threshold =
                        a2c_enabled.then(|| msaa::alpha_to_coverage_threshold(msaa_samples, s));
                    let target: &mut RenderTarget = if is_default {
                        let Some(target) = self.default_msaa_slices.get_mut(s) else {
                            continue;
                        };
                        target
                    } else {
                        let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) else {
                            break;
                        };
                        if s == 0 {
                            &mut fbo.target
                        } else {
                            let Some(target) = fbo.msaa_slices.get_mut(s - 1) else {
                                continue;
                            };
                            target
                        }
                    };
                    self.rasterizer.set_vrs_2x2(false);
                    self.rasterizer.set_vrs_nearest(false);
                    self.rasterizer.draw_primitives_cached(
                        primitive,
                        vertices,
                        stride,
                        draw_program,
                        &program.fs_uniforms,
                        fs_sampler_set,
                        &slice_state,
                        target,
                        &mut self.fs_vm,
                        draw_kernel,
                    );
                    if self.rasterizer.last_draw_oom() {
                        draw_oom = true;
                    }
                    let passed_samples = target.samples_passed;
                    if passed_samples && self.occlusion_query_active {
                        self.samples_passed_counter = 1;
                    }
                }
                if is_default {
                    need_default_resolve = true;
                    self.dirty = true;
                }
            }
        } else {
            let indexed_triangles = dedup.is_some() && primitive == PrimitiveMode::Triangles;
            let mut done = 0u32;
            while done < instance_count {
                let group = group_instances.min(instance_count - done);
                let first_instance = base_instance.wrapping_add(done);
                self.clip_verts.begin(varying_slots);
                let cull = if fuse_cull && !indexed_triangles {
                    TriangleCull::for_draw(state, draw_height, self.clip_verts.stride())
                } else {
                    TriangleCull::None
                };
                if dedup.is_some() {
                    // Pack the deduped vertex list across instances so a 24-vertex mesh fills every
                    // lane instead of shading 16 + 8 padded lanes once per instance.
                    self.unique_verts.begin(varying_slots);
                    let collect_outcodes = matches!(cull, TriangleCull::Test { .. });
                    if collect_outcodes {
                        let needed = (group as usize).saturating_mul(self.used_verts.len());
                        if self.unique_outcodes.len() < needed {
                            self.unique_outcodes.resize(needed, 0);
                        }
                    }
                    let outcodes = if collect_outcodes {
                        Some(self.unique_outcodes.as_mut_slice())
                    } else {
                        None
                    };
                    let batches = shade_packed_instances(
                        &mut self.vs_vm,
                        per_vertex,
                        per_instance,
                        &data_slices,
                        &compiled.vs,
                        &program.vs_uniforms,
                        vs_sampler_set,
                        self.vs_plan.as_mut().map(|cache| &mut cache.plan),
                        &self.used_verts,
                        first_instance,
                        group,
                        inputs,
                        &mut self.vs_outputs,
                        varying_slots,
                        &mut self.unique_verts,
                        TriangleCull::None,
                        outcodes,
                    );
                    self.last_vertex_batches = self.last_vertex_batches.wrapping_add(batches);
                    if indexed_triangles {
                        if let Some(key) = cache_key {
                            store_clip_cache_indexed(
                                &self.unique_verts,
                                &self.dedup_remapped,
                                self.used_verts.len(),
                                group as usize,
                                &mut self.clip_cache,
                                key,
                                indices,
                            );
                        }
                    } else {
                        let unique_len = self.used_verts.len();
                        let stride = self.unique_verts.stride();
                        let precomputed = if collect_outcodes {
                            Some(self.unique_outcodes.as_slice())
                        } else {
                            None
                        };
                        // Both dedup builders leave the per-index slot list in `dedup_remapped`.
                        Self::expand_sparse_vertices(
                            &mut self.clip_verts,
                            &self.unique_verts,
                            stride,
                            unique_len,
                            group as usize,
                            &self.dedup_remapped,
                            cull,
                            precomputed,
                        );
                    }
                } else {
                    let shade_cull = match cull {
                        TriangleCull::Test { .. } => cull,
                        _ => TriangleCull::None,
                    };
                    let batches = shade_packed_instances(
                        &mut self.vs_vm,
                        per_vertex,
                        per_instance,
                        &data_slices,
                        &compiled.vs,
                        &program.vs_uniforms,
                        vs_sampler_set,
                        self.vs_plan.as_mut().map(|cache| &mut cache.plan),
                        indices,
                        first_instance,
                        group,
                        inputs,
                        &mut self.vs_outputs,
                        varying_slots,
                        &mut self.clip_verts,
                        shade_cull,
                        None,
                    );
                    self.last_vertex_batches = self.last_vertex_batches.wrapping_add(batches);
                    if matches!(cull, TriangleCull::RejectAll) {
                        self.clip_verts.clear();
                    }
                }
                // Store the raw vertex output before `reject_triangle_verts` trims it, so a hit
                // replays the same pre-cull stream the miss produced.
                if let Some(key) = cache_key {
                    if !indexed_triangles {
                        store_clip_cache_entry(
                            &self.clip_verts,
                            &mut self.clip_cache,
                            key,
                            indices,
                        );
                    }
                }
                if tf_capture {
                    let start = self.tf_staged_clip.len();
                    self.tf_staged_clip
                        .extend_from_slice(self.clip_verts.flat());
                    self.tf_staged_groups.push((
                        start,
                        indices.len(),
                        group as usize,
                        self.clip_verts.stride(),
                    ));
                }
                if discard {
                    done += group;
                    continue;
                }
                if primitive == PrimitiveMode::Triangles && !fuse_cull && !indexed_triangles {
                    // Rejecting here skips the clip, varying and bin work a culled triangle would
                    // only pay for before the rasterizer dropped it anyway.
                    Self::reject_triangle_verts(&mut self.clip_verts, state, draw_height);
                }
                if msaa_samples == 0 {
                    let target: &mut RenderTarget = if is_default {
                        &mut self.default_target
                    } else {
                        match self.framebuffers.get_mut(&draw_fbo) {
                            Some(fbo) => &mut fbo.target,
                            None => return,
                        }
                    };
                    let vrs_rgba8_ok = target
                        .colors
                        .iter()
                        .flatten()
                        .all(|plane| plane.as_f32_slice().is_none());
                    self.rasterizer.set_vrs_2x2(
                        self.quality.vrs_2x2
                            && vrs_rgba8_ok
                            && vrs_fbo_ok
                            && vrs_viewport_ok
                            && target.width >= 128
                            && target.height >= 128,
                    );
                    self.rasterizer.set_vrs_nearest(
                        self.quality.vrs_nearest && target.width >= 512 && target.height >= 512,
                    );
                    if indexed_triangles {
                        self.rasterizer.draw_indexed_triangles_with(
                            self.unique_verts.flat(),
                            self.unique_verts.stride(),
                            &self.dedup_remapped,
                            self.used_verts.len(),
                            group as usize,
                            draw_program,
                            &program.fs_uniforms,
                            fs_sampler_set,
                            state,
                            target,
                            &mut self.fs_vm,
                            draw_kernel,
                        );
                    } else {
                        let (vertices, stride) = (self.clip_verts.flat(), self.clip_verts.stride());
                        self.rasterizer.draw_primitives_cached(
                            primitive,
                            vertices,
                            stride,
                            draw_program,
                            &program.fs_uniforms,
                            fs_sampler_set,
                            state,
                            target,
                            &mut self.fs_vm,
                            draw_kernel,
                        );
                    }
                    if self.rasterizer.last_draw_oom() {
                        draw_oom = true;
                    }
                    let passed_samples = target.samples_passed;
                    if passed_samples && self.occlusion_query_active {
                        self.samples_passed_counter = 1;
                    }
                    if is_default {
                        self.dirty = true;
                    }
                } else {
                    for s in 0..msaa_samples as usize {
                        if (cov_mask >> s) & 1 == 0 {
                            continue;
                        }
                        let mut slice_state = base_state;
                        slice_state.sample_offset = offsets.get(s).copied().unwrap_or([0.0, 0.0]);
                        slice_state.alpha_to_coverage_threshold =
                            a2c_enabled.then(|| msaa::alpha_to_coverage_threshold(msaa_samples, s));
                        let target: &mut RenderTarget = if is_default {
                            let Some(target) = self.default_msaa_slices.get_mut(s) else {
                                continue;
                            };
                            target
                        } else {
                            let Some(fbo) = self.framebuffers.get_mut(&draw_fbo) else {
                                break;
                            };
                            if s == 0 {
                                &mut fbo.target
                            } else {
                                let Some(target) = fbo.msaa_slices.get_mut(s - 1) else {
                                    continue;
                                };
                                target
                            }
                        };
                        self.rasterizer.set_vrs_2x2(false);
                        self.rasterizer.set_vrs_nearest(false);
                        if indexed_triangles {
                            self.rasterizer.draw_indexed_triangles_with(
                                self.unique_verts.flat(),
                                self.unique_verts.stride(),
                                &self.dedup_remapped,
                                self.used_verts.len(),
                                group as usize,
                                draw_program,
                                &program.fs_uniforms,
                                fs_sampler_set,
                                &slice_state,
                                target,
                                &mut self.fs_vm,
                                draw_kernel,
                            );
                        } else {
                            let (vertices, stride) =
                                (self.clip_verts.flat(), self.clip_verts.stride());
                            self.rasterizer.draw_primitives_cached(
                                primitive,
                                vertices,
                                stride,
                                draw_program,
                                &program.fs_uniforms,
                                fs_sampler_set,
                                &slice_state,
                                target,
                                &mut self.fs_vm,
                                draw_kernel,
                            );
                        }
                        if self.rasterizer.last_draw_oom() {
                            draw_oom = true;
                        }
                        let passed_samples = target.samples_passed;
                        if passed_samples && self.occlusion_query_active {
                            self.samples_passed_counter = 1;
                        }
                    }
                    if is_default {
                        need_default_resolve = true;
                        self.dirty = true;
                    }
                }
                done += group;
            }
        }
        if need_default_resolve {
            self.resolve_default_msaa();
        }
        if tf_capture {
            let bound = self.bound_transform_feedback;
            let layout = self
                .transform_feedbacks
                .get(&bound)
                .and_then(|tf| self.programs.get(&tf.program))
                .and_then(|program| program.tf_layout.clone());
            if let Some(layout) = layout {
                for group_index in 0..self.tf_staged_groups.len() {
                    let (start, vertex_count, instance_count, stride) =
                        self.tf_staged_groups[group_index];
                    let stream = self.tf_staged_clip.get(start..).unwrap_or(&[]);
                    let Some(tf) = self.transform_feedbacks.get_mut(&bound) else {
                        break;
                    };
                    let written = capture_primitives(
                        &super::transform_feedback::TfStream {
                            draw_mode: primitive,
                            vertex_count,
                            instance_count,
                            clip_verts: stream,
                            clip_stride: stride,
                        },
                        &layout,
                        tf,
                        &mut self.buffers,
                    );
                    if written > 0 {
                        self.tf_primitives_written_counter =
                            self.tf_primitives_written_counter.saturating_add(written);
                    }
                }
            }
        }
        if draw_oom {
            self.set_error(constants::OUT_OF_MEMORY);
        }
        if let Some(program) = self.programs.get_mut(&pid) {
            program.clip_cache_gen = vs_uniform_gen;
            self.last_vs_draw = (pid, program.uniform_gen);
        }
        self.trim_draw_scratch(draw_oom);
        if !discard {
            if early_color_dirty {
                self.mark_fbo_draw_depth_stencil_dirty(draw_fbo);
            } else {
                self.mark_fbo_draw_dirty(draw_fbo);
            }
        }
    }

    /// Drops triangles that cannot produce a fragment, so no clip, varying or bin work is
    /// spent on them. The tests mirror the rasterizer's, so the pixels are unchanged.
    #[inline(never)]
    pub(super) fn reject_triangle_verts(
        clip_verts: &mut ClipVerts,
        state: &DrawState,
        height: u32,
    ) {
        let stride = clip_verts.stride();
        reject_triangle_flat(clip_verts.flat_mut(), stride, state, height);
    }

    /// Replaces a rejected draw's rasterizer scratch with a fresh capped one.
    #[cold]
    #[inline(never)]
    pub(super) fn replace_rasterizer(&mut self) {
        // `Rasterizer` exposes no capacity accessor, so rebuild it and restore its state.
        let mut rasterizer = Self::boxed_rasterizer(self.max_memory_bytes);
        rasterizer.set_vrs_2x2(self.quality.vrs_2x2);
        self.rasterizer = rasterizer;
    }

    /// Releases oversized scratch after a one-off draw so it cannot pin memory between frames.
    pub(super) fn trim_draw_scratch(&mut self, draw_oom: bool) {
        if self.remap.capacity().saturating_mul(size_of::<u32>()) > MAX_RETAINED_SCRATCH_BYTES
            || self.used_verts.capacity().saturating_mul(size_of::<u32>())
                > MAX_RETAINED_SCRATCH_BYTES
            || self
                .dedup_remapped
                .capacity()
                .saturating_mul(size_of::<u32>())
                > MAX_RETAINED_SCRATCH_BYTES
        {
            self.dedup_cache_valid = false;
        }
        trim_clip_verts(&mut self.clip_verts);
        trim_clip_verts(&mut self.unique_verts);
        trim_scratch(&mut self.tf_staged_clip);
        trim_scratch(&mut self.tf_staged_groups);
        trim_scratch(&mut self.remap);
        trim_scratch(&mut self.remap_stamp);
        trim_scratch(&mut self.used_verts);
        trim_scratch(&mut self.dedup_keys);
        trim_scratch(&mut self.dedup_vals);
        trim_scratch(&mut self.dedup_stamp);
        trim_scratch(&mut self.dedup_remapped);
        trim_scratch(&mut self.dedup_cached_indices);
        if draw_oom {
            self.replace_rasterizer();
        }
    }
}

#[cfg(test)]
mod vs_uniform_gen_tests {
    use super::*;

    fn context(api: GlApi) -> GlContext {
        GlContext::new(ContextConfig {
            width: 8,
            height: 8,
            api,
            depth: true,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context")
    }

    fn link(ctx: &mut GlContext, vs: &str, fs: &str) -> u32 {
        let vs_id = ctx.create_shader(constants::VERTEX_SHADER);
        ctx.shader_source(vs_id, vs);
        assert!(
            ctx.compile_shader(vs_id),
            "vertex shader: {}",
            ctx.get_shader_info_log(vs_id)
        );
        let fs_id = ctx.create_shader(constants::FRAGMENT_SHADER);
        ctx.shader_source(fs_id, fs);
        assert!(
            ctx.compile_shader(fs_id),
            "fragment shader: {}",
            ctx.get_shader_info_log(fs_id)
        );
        let program = ctx.create_program();
        ctx.attach_shader(program, vs_id);
        ctx.attach_shader(program, fs_id);
        assert!(
            ctx.link_program(program),
            "link: {}",
            ctx.get_program_info_log(program)
        );
        program
    }

    fn f32_bytes(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    /// Left-half quad in clip space: pixel (1, 4) is inside, pixel (6, 4) is outside.
    const LEFT_QUAD: [f32; 12] = [
        -1.0, -1.0, 0.0, -1.0, 0.0, 1.0, -1.0, -1.0, 0.0, 1.0, -1.0, 1.0,
    ];

    fn quad_vao(ctx: &mut GlContext, stride: i32, index_attr: Option<(u32, usize)>) -> u32 {
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        if index_attr.is_some() {
            let mut data = Vec::with_capacity(LEFT_QUAD.len() * 3);
            for vertex in LEFT_QUAD.chunks_exact(2) {
                data.extend_from_slice(&vertex[0].to_le_bytes());
                data.extend_from_slice(&vertex[1].to_le_bytes());
                data.extend_from_slice(&0.0f32.to_le_bytes());
            }
            ctx.buffer_data(constants::ARRAY_BUFFER, &data);
        } else {
            ctx.buffer_data(constants::ARRAY_BUFFER, &f32_bytes(&LEFT_QUAD));
        }
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, stride, 0);
        ctx.enable_vertex_attrib_array(0);
        if let Some((location, offset)) = index_attr {
            ctx.vertex_attrib_pointer(location, 1, constants::FLOAT, false, stride, offset);
            ctx.enable_vertex_attrib_array(location);
        }
        vao
    }

    fn pixel(ctx: &mut GlContext, x: i32, y: i32) -> [u8; 4] {
        let rgba = ctx.read_pixels(x, y, 1, 1);
        [rgba[0], rgba[1], rgba[2], rgba[3]]
    }

    fn gens(ctx: &GlContext, program: u32) -> (u64, u64) {
        let program = ctx.programs.get(&program).expect("program");
        (program.uniform_gen, program.vs_uniform_gen)
    }

    #[test]
    fn fragment_only_uniform_write_keeps_vs_clip_cache() {
        let mut ctx = context(GlApi::WebGl1);
        let program = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nuniform vec2 u_shift;\n\
             void main(){gl_Position=vec4(a_pos+u_shift,0.0,1.0);}",
            "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
        );
        ctx.use_program(program);
        quad_vao(&mut ctx, 8, None);
        let shift = ctx.get_uniform_location(program, "u_shift");
        let color = ctx.get_uniform_location(program, "u_color");
        assert!(shift >= 0 && color >= 0);
        ctx.uniform2f(shift, 0.0, 0.0);
        ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 0);
        assert_eq!(pixel(&mut ctx, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [0, 0, 0, 255]);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 1);

        let (uniform_gen, vs_gen) = gens(&ctx, program);
        ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
        let (next_uniform, next_vs) = gens(&ctx, program);
        assert_ne!(next_uniform, uniform_gen);
        assert_eq!(next_vs, vs_gen, "FS-only write bumped vs_uniform_gen");
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(
            ctx.clip_cache_hits, 2,
            "FS-only write missed the clip cache"
        );
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 255, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [0, 0, 0, 255]);

        ctx.uniform2f(shift, 1.0, 0.0);
        assert_ne!(gens(&ctx, program).1, vs_gen);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(
            ctx.clip_cache_hits, 2,
            "VS uniform write must miss the cache"
        );
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 0, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [0, 255, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn dynamic_uniform_array_write_bumps_vs_generation() {
        let mut ctx = context(GlApi::WebGl1);
        let program = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute float a_idx;\n\
             uniform vec2 u_offsets[4];\n\
             void main(){int i=int(a_idx);gl_Position=vec4(a_pos+u_offsets[i],0.0,1.0);}",
            "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
        );
        ctx.use_program(program);
        let index_loc = ctx.get_attrib_location(program, "a_idx");
        assert!(index_loc >= 0);
        quad_vao(&mut ctx, 12, Some((index_loc as u32, 8)));
        let offsets0 = ctx.get_uniform_location(program, "u_offsets[0]");
        let offsets1 = ctx.get_uniform_location(program, "u_offsets[1]");
        let color = ctx.get_uniform_location(program, "u_color");
        assert!(offsets0 >= 0 && offsets1 >= 0 && color >= 0);
        ctx.uniform2fv(offsets0, &[0.0; 8]);
        ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 1);
        assert_eq!(pixel(&mut ctx, 1, 4), [255, 0, 0, 255]);

        let vs_gen = gens(&ctx, program).1;
        ctx.uniform2fv(offsets1, &[1.0, 0.0]);
        assert_ne!(
            gens(&ctx, program).1,
            vs_gen,
            "dynamic array element write did not bump vs_uniform_gen"
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(
            ctx.clip_cache_hits, 1,
            "dynamic array write must miss the cache"
        );
        assert_eq!(pixel(&mut ctx, 1, 4), [255, 0, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [0, 0, 0, 255]);

        let vs_gen = gens(&ctx, program).1;
        ctx.uniform2fv(offsets0, &[1.0, 0.0]);
        assert_ne!(gens(&ctx, program).1, vs_gen);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 1);
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 0, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [255, 0, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn vertex_uniform_block_write_bumps_vs_generation() {
        let mut ctx = context(GlApi::WebGl2);
        let program = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nlayout(location=0) in vec2 a_pos;\n\
             layout(std140) uniform Xform { vec4 u_shift; };\n\
             void main(){gl_Position=vec4(a_pos+u_shift.xy,0.0,1.0);}",
            "#version 300 es\nprecision mediump float;\nuniform vec4 u_color;\n\
             out vec4 fragColor;\nvoid main(){fragColor=u_color;}",
        );
        ctx.use_program(program);
        quad_vao(&mut ctx, 8, None);
        let color = ctx.get_uniform_location(program, "u_color");
        assert!(color >= 0);
        let block = ctx.get_uniform_block_index(program, "Xform");
        assert_ne!(block, constants::INVALID_INDEX);
        let ubo = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &f32_bytes(&[0.0; 4]));
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, ubo);
        ctx.uniform_block_binding(program, block, 0);
        ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 1);
        assert_eq!(pixel(&mut ctx, 1, 4), [255, 0, 0, 255]);

        let vs_gen = gens(&ctx, program).1;
        ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
        assert_eq!(gens(&ctx, program).1, vs_gen);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(
            ctx.clip_cache_hits, 2,
            "FS-only write missed the clip cache"
        );
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 255, 0, 255]);

        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_sub_data(
            constants::UNIFORM_BUFFER,
            0,
            &f32_bytes(&[1.0, 0.0, 0.0, 0.0]),
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_ne!(
            gens(&ctx, program).1,
            vs_gen,
            "VS uniform block change did not bump vs_uniform_gen"
        );
        assert_eq!(ctx.clip_cache_hits, 2, "VS block write must miss the cache");
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 0, 0, 255]);
        assert_eq!(pixel(&mut ctx, 6, 4), [0, 255, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn fragment_only_uniform_block_write_keeps_vs_clip_cache() {
        let mut ctx = context(GlApi::WebGl2);
        let program = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nlayout(location=0) in vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision mediump float;\n\
             layout(std140) uniform Tint { vec4 u_tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=u_tint;}",
        );
        ctx.use_program(program);
        quad_vao(&mut ctx, 8, None);
        let block = ctx.get_uniform_block_index(program, "Tint");
        assert_ne!(block, constants::INVALID_INDEX);
        let ubo = ctx.create_buffer();
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_data(constants::UNIFORM_BUFFER, &f32_bytes(&[1.0, 0.0, 0.0, 1.0]));
        ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, ubo);
        ctx.uniform_block_binding(program, block, 0);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(ctx.clip_cache_hits, 1);
        assert_eq!(pixel(&mut ctx, 1, 4), [255, 0, 0, 255]);

        let vs_gen = gens(&ctx, program).1;
        ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
        ctx.buffer_sub_data(
            constants::UNIFORM_BUFFER,
            0,
            &f32_bytes(&[0.0, 1.0, 0.0, 1.0]),
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 6);
        assert_eq!(
            gens(&ctx, program).1,
            vs_gen,
            "FS-only block write bumped vs_uniform_gen"
        );
        assert_eq!(
            ctx.clip_cache_hits, 2,
            "FS-only block write missed the clip cache"
        );
        assert_eq!(pixel(&mut ctx, 1, 4), [0, 255, 0, 255]);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }

    #[test]
    fn indexed_dedup_cache_hit_matches_miss() {
        let mut ctx = context(GlApi::WebGl2);
        let program = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nattribute float a_id;\n\
             varying float v_id;\n\
             void main(){v_id=a_id;gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvarying float v_id;\n\
             void main(){gl_FragColor=vec4(v_id,0.25,0.5,1.0);}",
        );
        ctx.use_program(program);
        let vao = ctx.create_vertex_array();
        ctx.bind_vertex_array(vao);
        let vbo = ctx.create_buffer();
        ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
        let mut verts = Vec::new();
        for iy in 0..4u32 {
            for ix in 0..4u32 {
                let x = -0.9 + ix as f32 * 0.6;
                let y = -0.9 + iy as f32 * 0.6;
                let id = (iy * 4 + ix) as f32 / 15.0;
                for value in [x, y, id] {
                    verts.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
        ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 12, 0);
        ctx.enable_vertex_attrib_array(0);
        let id_loc = ctx.get_attrib_location(program, "a_id");
        assert!(id_loc >= 0, "missing a_id attribute");
        ctx.vertex_attrib_pointer(id_loc as u32, 1, constants::FLOAT, false, 12, 8);
        ctx.enable_vertex_attrib_array(id_loc as u32);
        let mut indices = Vec::new();
        for iy in 0..3u32 {
            for ix in 0..3u32 {
                let a = iy * 4 + ix;
                let b = a + 4;
                let c = a + 1;
                let d = b + 1;
                for index in [a, b, c, c, b, d] {
                    indices.extend_from_slice(&(index as u16).to_le_bytes());
                }
            }
        }
        let ibo = ctx.create_buffer();
        ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ibo);
        ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &indices);
        let count = (indices.len() / 2) as i32;
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, count, constants::UNSIGNED_SHORT, 0);
        let miss = ctx.read_pixels(0, 0, 8, 8);
        assert_eq!(ctx.clip_cache_hits, 0, "first indexed draw must miss");
        assert_eq!(
            ctx.clip_cache.entries.len(),
            1,
            "indexed draw stored no entry"
        );
        let stride = CLIP_HEADER_FLOATS + ctx.active_varying_slots();
        assert_eq!(
            ctx.clip_cache.entries[0].clip.len(),
            count as usize * stride,
            "indexed entry must keep the expanded stream"
        );
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.draw_elements(constants::TRIANGLES, count, constants::UNSIGNED_SHORT, 0);
        assert_eq!(ctx.clip_cache_hits, 1, "repeat indexed draw must hit");
        assert_eq!(
            ctx.read_pixels(0, 0, 8, 8),
            miss,
            "cache hit changed pixels"
        );
        assert!(
            miss.chunks_exact(4).any(|px| px[0] != 0),
            "indexed mesh painted nothing"
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
}
