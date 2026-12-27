// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertex shading, clip-vertex building, culling, and draw chunking.

use super::prelude::*;

/// Empty sampler set for a vertex stage that declares no samplers, so a draw builds none.
pub(super) const NO_SAMPLERS: BoundSamplers<'static> = BoundSamplers {
    units: [None; MAX_SAMPLERS],
    plans: [None; MAX_SAMPLERS],
};

/// Runtime-indexed uniform-block sync dispatch, keeping `sync_uniform_blocks` outlined.
pub(super) type SyncUniformBlocksFn = fn(&mut GlContext, u32);

pub(super) fn sync_uniform_blocks_skip(_: &mut GlContext, _: u32) {}

pub(super) const SYNC_UNIFORM_BLOCKS: [SyncUniformBlocksFn; 2] =
    [sync_uniform_blocks_skip, GlContext::sync_uniform_blocks];

/// Runtime-indexed specialization dispatch, keeping the cold compile path off draws.
pub(super) type SelectFsVariantFn = fn(&mut GlContext, u32) -> Option<usize>;

pub(super) fn select_fs_variant_skip(_: &mut GlContext, _: u32) -> Option<usize> {
    None
}

pub(super) const SELECT_FS_VARIANT: [SelectFsVariantFn; 2] =
    [select_fs_variant_skip, GlContext::select_fs_variant];

/// Runtime-indexed clip-cache key dispatch, keeping `clip_cache_key` out of `draw_indices`.
pub(super) type ClipCacheKeyFn = fn(
    &mut GlContext,
    u32,
    PrimitiveMode,
    &[u32],
    u32,
    u32,
    usize,
    bool,
    Option<u64>,
) -> Option<u128>;

#[allow(clippy::too_many_arguments)]
pub(super) fn clip_cache_key_skip(
    _: &mut GlContext,
    _: u32,
    _: PrimitiveMode,
    _: &[u32],
    _: u32,
    _: u32,
    _: usize,
    _: bool,
    _: Option<u64>,
) -> Option<u128> {
    None
}

pub(super) const CLIP_CACHE_KEY: [ClipCacheKeyFn; 2] =
    [clip_cache_key_skip, GlContext::clip_cache_key];

/// Immutable sampler sources one draw resolves a stage's linked sampler slots against.
pub(super) struct SamplerSources<'a> {
    pub(super) textures: &'a IdMap<Texture>,
    pub(super) samplers: &'a IdMap<SamplerState>,
    pub(super) bound_2d: &'a [u32; MAX_TEXTURE_UNITS],
    pub(super) bound_cube: &'a [u32; MAX_TEXTURE_UNITS],
    pub(super) bound_array: &'a [u32; MAX_TEXTURE_UNITS],
    pub(super) bound_3d: &'a [u32; MAX_TEXTURE_UNITS],
    pub(super) bound_sampler: &'a [u32; MAX_TEXTURE_UNITS],
    pub(super) nearest_mips: bool,
    pub(super) webgl2: bool,
    pub(super) api: GlApi,
    pub(super) oes_texture_float_linear: bool,
    pub(super) oes_texture_half_float_linear: bool,
}

impl<'a> SamplerSources<'a> {
    /// Texture id bound to `target` on `unit`, as `GlContext::sampler_binding` resolves it.
    pub(super) fn binding(&self, target: TextureTarget, unit: usize) -> u32 {
        match target {
            TextureTarget::CubeMap => self.bound_cube[unit],
            TextureTarget::Tex2DArray => self.bound_array[unit],
            TextureTarget::Tex3D => self.bound_3d[unit],
            TextureTarget::Tex2D => self.bound_2d[unit],
        }
    }

    /// Binds one stage's linked sampler slots, skipping units with no complete texture.
    pub(super) fn bind_stage(
        &self,
        slots: &[u8],
        targets: &[TextureTarget],
        units: &[u32; MAX_SAMPLERS],
        out: &mut BoundSamplers<'a>,
    ) {
        for (index, &slot) in slots.iter().enumerate() {
            let Some(&unit_value) = units.get(slot as usize) else {
                continue;
            };
            let unit = unit_value as usize;
            if unit >= MAX_TEXTURE_UNITS {
                continue;
            }
            let target = targets.get(index).copied().unwrap_or(TextureTarget::Tex2D);
            let texture_id = self.binding(target, unit);
            if texture_id == 0 {
                continue;
            }
            let Some(texture) = self.textures.get(&texture_id) else {
                continue;
            };
            let sampler_id = self.bound_sampler[unit];
            let mut effective = if sampler_id != 0 {
                self.samplers
                    .get(&sampler_id)
                    .copied()
                    .unwrap_or(texture.sampler)
            } else {
                texture.sampler
            };
            // WebGL 2 samples every depth texture as `(D, 0, 0, 1)`; WebGL 1 keeps the
            // `WEBGL_depth_texture` luminance expansion `(D, D, D, 1)`.
            effective.depth_red_only = self.webgl2;
            // A sampler uses linear filtering for mag LINEAR or min LINEAR/NEAREST_MIPMAP_LINEAR/
            // LINEAR_MIPMAP_NEAREST/LINEAR_MIPMAP_LINEAR.
            let linear_filtering = effective.mag_filter == FilterMode::Linear
                || effective.min_filter == FilterMode::Linear
                || effective.mip_filter == MipFilterMode::Linear;
            // `balanced` lowers the sampler copy only: the stored state still reports the
            // spec-exact `LINEAR_MIPMAP_LINEAR` from `getTexParameter`, and a `LINEAR`
            // mip blend becomes a nearest-mip tap (4 taps instead of 8).
            if self.nearest_mips && effective.mip_filter == MipFilterMode::Linear {
                effective.mip_filter = MipFilterMode::Nearest;
            }
            // An incomplete texture samples `(0, 0, 0, 1)`, so leave its unit unbound.
            if !texture.is_complete_with_sampler(&effective, self.webgl2) {
                continue;
            }
            // WebGL 2 depth textures without compare mode are not filterable: a LINEAR filter
            // makes them incomplete, unlike WebGL 1 `WEBGL_depth_texture` or shadow samplers.
            let depth_linear_incomplete = self.api == GlApi::WebGl2
                && linear_filtering
                && effective.compare_mode == constants::NONE
                && texture
                    .level_format(0, effective.base_level)
                    .is_some_and(TexFormat::is_depth);
            if linear_filtering
                && (depth_linear_incomplete
                    || !texture.linear_filter_complete(
                        &effective,
                        self.api,
                        self.oes_texture_float_linear,
                        self.oes_texture_half_float_linear,
                    ))
            {
                continue;
            }
            out.bind(slot, texture, effective);
        }
    }
}

/// Extracts one output slot's lane for one vertex, or a default value.
#[inline(always)]
pub(super) fn lane_value(slot: Option<&Lane16>, quad: usize, lane: usize, default: f32) -> f32 {
    let Some(lane4) = slot.and_then(|lanes| lanes.0.get(quad)) else {
        return default;
    };
    let values = lane4.to_f32s();
    match lane {
        0 => values[0],
        1 => values[1],
        2 => values[2],
        _ => values[3],
    }
}

/// Outcode of one quad's clip lanes, SIMD on wasm and scalar elsewhere.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn clip_outcode_quad(clip: [Lane4; 4]) -> [u8; 4] {
    clip_outcode_lane4(clip[0], clip[1], clip[2], clip[3])
}

/// Outcode of one quad's clip lanes, SIMD on wasm and scalar elsewhere.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn clip_outcode_quad(clip: [Lane4; 4]) -> [u8; 4] {
    let x = clip[0].to_f32s();
    let y = clip[1].to_f32s();
    let z = clip[2].to_f32s();
    let w = clip[3].to_f32s();
    core::array::from_fn(|lane| clip_outcode(x[lane], y[lane], z[lane], w[lane]))
}

/// Writes outcodes for a short outcode slice, stopping when either side runs out.
#[inline(never)]
pub(super) fn write_clip_outcodes_fallback(
    data: &[f32],
    stride: usize,
    codes: &mut [u8],
    written: usize,
) {
    for row_index in 0..written {
        let Some(dst) = codes.get_mut(row_index) else {
            break;
        };
        let base = row_index.saturating_mul(stride);
        let Some(row) = data.get(base..base.saturating_add(stride)) else {
            break;
        };
        let Some(&[x, y, z, w]) = row.get(..4) else {
            break;
        };
        *dst = clip_outcode(x, y, z, w);
    }
}

/// Appends `batch_len` clip vertices with a runtime stride, transposing each quad.
#[inline(never)]
pub(super) fn append_clip_vertices_stride(
    outputs: &[Lane16],
    batch_len: usize,
    out: &mut ClipVerts,
    outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    // Zero stride no-ops below; guard so LLVM drops the `chunks_exact_mut` assert.
    if stride == 0 {
        return;
    }
    let written = batch_len.min(16);
    let out_vec = out.flat_mut();
    let start = out_vec.len();
    out_vec.resize(start + batch_len * stride, 0.0);
    let Some(vertices) = out_vec.get_mut(start..) else {
        return;
    };
    let Some(slots) = outputs.get(..stride) else {
        return;
    };
    let (column_groups, column_tail) = slots.as_chunks::<4>();
    let Some((first_group, rest_groups)) = column_groups.split_first() else {
        return;
    };
    let full_quads = (written >> 2).min(4);
    let mut exact: Option<&mut [u8]> = None;
    let mut fallback: Option<&mut [u8]> = None;
    if let Some(codes) = outcodes {
        if codes.len() >= written {
            exact = codes.get_mut(..written);
        } else {
            fallback = Some(codes);
        }
    }
    let (code_chunks, code_tail) = match exact {
        Some(exact) => exact.as_chunks_mut::<4>(),
        None => (&mut [][..], &mut [][..]),
    };
    let mut rows = vertices.chunks_exact_mut(stride);
    for quad in 0..full_quads {
        let (Some(r0), Some(r1), Some(r2), Some(r3)) =
            (rows.next(), rows.next(), rows.next(), rows.next())
        else {
            return;
        };
        let clip = [
            first_group[0].0[quad],
            first_group[1].0[quad],
            first_group[2].0[quad],
            first_group[3].0[quad],
        ];
        let (r0_chunks, r0_tail) = r0.as_chunks_mut::<4>();
        let (r1_chunks, r1_tail) = r1.as_chunks_mut::<4>();
        let (r2_chunks, r2_tail) = r2.as_chunks_mut::<4>();
        let (r3_chunks, r3_tail) = r3.as_chunks_mut::<4>();
        let rows4 = Lane4::transpose4(clip);
        if let Some(chunk) = r0_chunks.first_mut() {
            *chunk = rows4[0].to_f32s();
        }
        if let Some(chunk) = r1_chunks.first_mut() {
            *chunk = rows4[1].to_f32s();
        }
        if let Some(chunk) = r2_chunks.first_mut() {
            *chunk = rows4[2].to_f32s();
        }
        if let Some(chunk) = r3_chunks.first_mut() {
            *chunk = rows4[3].to_f32s();
        }
        for ((((group, c0), c1), c2), c3) in rest_groups
            .iter()
            .zip(r0_chunks.iter_mut().skip(1))
            .zip(r1_chunks.iter_mut().skip(1))
            .zip(r2_chunks.iter_mut().skip(1))
            .zip(r3_chunks.iter_mut().skip(1))
        {
            let rows4 = Lane4::transpose4([
                group[0].0[quad],
                group[1].0[quad],
                group[2].0[quad],
                group[3].0[quad],
            ]);
            *c0 = rows4[0].to_f32s();
            *c1 = rows4[1].to_f32s();
            *c2 = rows4[2].to_f32s();
            *c3 = rows4[3].to_f32s();
        }
        for ((((slot, t0), t1), t2), t3) in column_tail
            .iter()
            .zip(r0_tail.iter_mut())
            .zip(r1_tail.iter_mut())
            .zip(r2_tail.iter_mut())
            .zip(r3_tail.iter_mut())
        {
            let values = slot.0[quad].to_f32s();
            *t0 = values[0];
            *t1 = values[1];
            *t2 = values[2];
            *t3 = values[3];
        }
        if let Some(code) = code_chunks.get_mut(quad) {
            *code = clip_outcode_quad(clip);
        }
    }
    for lane in 0..written - full_quads * 4 {
        let Some(row) = rows.next() else { return };
        for (cell, slot) in row.iter_mut().zip(slots.iter()) {
            if let Some(&lane4) = slot.0.get(full_quads) {
                let values = lane4.to_f32s();
                *cell = match lane {
                    0 => values[0],
                    1 => values[1],
                    2 => values[2],
                    _ => values[3],
                };
            }
        }
        if let Some(code) = code_tail.get_mut(lane) {
            let Some(&[x, y, z, w]) = row.get(..4) else {
                continue;
            };
            *code = clip_outcode(x, y, z, w);
        }
    }
    if let Some(codes) = fallback {
        write_clip_outcodes_fallback(vertices, stride, codes, written);
    }
}

/// Appends clip vertices when the stream stride does not match a fixed varying count.
#[inline(never)]
pub(super) fn append_clip_vertices_runtime(
    outputs: &[Lane16],
    batch_len: usize,
    count: usize,
    out: &mut ClipVerts,
    mut outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    let written = batch_len.min(16);
    let out_vec = out.flat_mut();
    let start = out_vec.len();
    out_vec.resize(start + batch_len * stride, 0.0);
    let Some(vertices) = out_vec.get_mut(start..) else {
        return;
    };
    let vary_limit = count.min(stride.saturating_sub(CLIP_HEADER_FLOATS));
    let clip_x = outputs.first();
    let clip_y = outputs.get(1);
    let clip_z = outputs.get(2);
    let clip_w = outputs.get(3);
    let point_slot = outputs.get(vert_out::POINT_SIZE as usize);
    let mut row_index = 0;
    while row_index < written {
        let Some(row) = vertices.get_mut(row_index * stride..row_index * stride + stride) else {
            break;
        };
        let quad = row_index >> 2;
        let lane = row_index & 3;
        if let Some(cell) = row.get_mut(0) {
            *cell = lane_value(clip_x, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(1) {
            *cell = lane_value(clip_y, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(2) {
            *cell = lane_value(clip_z, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(3) {
            *cell = lane_value(clip_w, quad, lane, 0.0);
        }
        if let Some(cell) = row.get_mut(4) {
            *cell = lane_value(point_slot, quad, lane, 1.0);
        }
        for index in 0..vary_limit {
            if let Some(cell) = row.get_mut(CLIP_HEADER_FLOATS + index) {
                *cell = lane_value(
                    outputs.get(vert_out::VARYING_BASE as usize + index),
                    quad,
                    lane,
                    0.0,
                );
            }
        }
        if let Some(codes) = outcodes.as_deref_mut() {
            if let Some(dst) = codes.get_mut(row_index) {
                *dst = clip_outcode(row[0], row[1], row[2], row[3]);
            }
        }
        row_index += 1;
    }
}

/// Appends `batch_len` compact clip vertices, transposing each output slot once per batch.
#[inline(never)]
pub(super) fn append_clip_vertices(
    outputs: &[Lane16],
    batch_len: usize,
    varying_slots: usize,
    out: &mut ClipVerts,
    outcodes: Option<&mut [u8]>,
) {
    let stride = out.stride();
    if stride < CLIP_HEADER_FLOATS || batch_len == 0 {
        return;
    }
    let count = varying_slots.min(MAX_VARYING_SLOTS);
    if outputs.len() >= stride && stride == CLIP_HEADER_FLOATS + count {
        append_clip_vertices_stride(outputs, batch_len, out, outcodes);
        return;
    }
    append_clip_vertices_runtime(outputs, batch_len, count, out, outcodes);
}

/// Executes a folded vertex plan, outlined so `shade_batch` keeps no inlined plan frame.
#[inline(never)]
pub(super) fn exec_vertex_plan(
    plan: &VsFastPlan,
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
) {
    plan.exec_16(inputs, outputs);
}

/// Builds the VM builtin table, returning zeros when the shader loads no builtin.
#[inline(never)]
pub(super) fn build_vertex_builtins(
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    active: bool,
) -> VertexBuiltins {
    if active {
        VertexBuiltins {
            vertex_id: Lane16::from_array(lane_indices.map(f32::from_bits)),
            instance_id: Lane16::from_array(lane_instances.map(f32::from_bits)),
        }
    } else {
        VertexBuiltins {
            vertex_id: Lane16::zero(),
            instance_id: Lane16::zero(),
        }
    }
}

/// Executes one vertex batch through the shader VM, outlined so builtins stay off shade_batch.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn exec_vertex_vm(
    vm: &mut ShaderVm,
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
) {
    let builtins = build_vertex_builtins(
        lane_indices,
        lane_instances,
        shader.reflection.builtin_mask != 0,
    );
    type ExecVertex = fn(
        &mut ShaderVm,
        &CompiledShader,
        &[f32],
        &dyn crate::shader::ir::TextureSampler,
        &VertexBuiltins,
        &[Lane16],
        &mut [Lane16],
    );
    let exec: ExecVertex = core::hint::black_box(ShaderVm::exec_vertex);
    exec(vm, shader, uniforms, samplers, &builtins, inputs, outputs);
}

/// Runs one 16-lane vertex batch and appends its `batch_len` clip vertices.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn shade_batch(
    vm: &mut ShaderVm,
    per_vertex: &[ResolvedAttrib],
    per_instance: &[ResolvedAttrib],
    data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    plan: Option<&mut VsFastPlan>,
    lane_indices: &[u32; 16],
    lane_instances: &[u32; 16],
    runs: LaneRuns,
    batch_len: usize,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
    varying_slots: usize,
    out: &mut ClipVerts,
    outcodes: Option<&mut [u8]>,
) {
    GlContext::fetch_attrib_inputs_instanced(
        per_vertex,
        per_instance,
        data_slices,
        lane_indices,
        lane_instances,
        runs,
        inputs,
    );
    match plan {
        Some(plan) => {
            // A `divisor > 0` attribute is one value per instance, so its coefficients fold
            // once per batch from the lanes already fetched above.
            plan.bind_lanes(inputs);
            exec_vertex_plan(plan, inputs, outputs);
        }
        None => {
            exec_vertex_vm(
                vm,
                shader,
                uniforms,
                samplers,
                lane_indices,
                lane_instances,
                inputs,
                outputs,
            );
        }
    }
    append_clip_vertices(outputs, batch_len, varying_slots, out, outcodes);
}

/// Reads one non-float component, normalizing 32-bit integers through f64 so large
/// magnitudes keep full precision as GLES 3.0 specifies.
pub(super) fn generic_component_wide(
    attrib: &ResolvedAttrib,
    data: &[u8],
    base: usize,
    comp: usize,
) -> f32 {
    if comp < attrib.size && attrib.normalized {
        let at = base.saturating_add(comp.saturating_mul(attrib.comp_size));
        match attrib.ty {
            constants::UNSIGNED_INT => {
                return read_u32(data, at)
                    .map_or(0.0, |value| (value as f64 / u32::MAX as f64) as f32);
            }
            constants::INT => {
                return read_i32(data, at).map_or(0.0, |value| {
                    (value as f64 / i32::MAX as f64).max(-1.0) as f32
                });
            }
            _ => {}
        }
    }
    generic_component(attrib, data, base, comp)
}

/// Fills sixteen lanes of a non-float attribute from explicit per-lane byte bases.
pub(super) fn fetch_generic_bases(
    attrib: &ResolvedAttrib,
    data: &[u8],
    bases: &[usize; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    let mut components = [[0.0f32; 16]; 4];
    for (lane, &base) in bases.iter().enumerate() {
        for (comp, values) in components.iter_mut().enumerate() {
            if let Some(entry) = values.get_mut(lane) {
                *entry = generic_component_wide(attrib, data, base, comp);
            }
        }
    }
    if let Some(quad) = input_quad_mut(inputs, attrib.slot) {
        quad[0] = Lane16::from_array(components[0]);
        quad[1] = Lane16::from_array(components[1]);
        quad[2] = Lane16::from_array(components[2]);
        quad[3] = Lane16::from_array(components[3]);
    }
}

/// True when an attribute needs the f64-normalized 32-bit integer conversion path.
fn needs_wide_normalization(attrib: &ResolvedAttrib) -> bool {
    attrib.normalized && matches!(attrib.ty, constants::INT | constants::UNSIGNED_INT)
}

/// Per-vertex generic attribute fetch using f64 conversion for normalized 32-bit integers.
#[inline(never)]
pub(super) fn fetch_generic_vertex_wide(
    attrib: &ResolvedAttrib,
    data: &[u8],
    indices: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if !needs_wide_normalization(attrib) {
        fetch_generic_vertex(attrib, data, indices, inputs);
        return;
    }
    let bases = core::array::from_fn(|lane| {
        (indices[lane] as usize)
            .saturating_mul(attrib.stride)
            .saturating_add(attrib.offset)
    });
    fetch_generic_bases(attrib, data, &bases, inputs);
}

/// Per-instance generic attribute fetch using f64 conversion for normalized 32-bit integers.
#[inline(never)]
pub(super) fn fetch_generic_instance_wide(
    attrib: &ResolvedAttrib,
    data: &[u8],
    instances: &[u32; 16],
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
) {
    if !needs_wide_normalization(attrib) {
        fetch_generic_instance(attrib, data, instances, inputs);
        return;
    }
    let bases = core::array::from_fn(|lane| instance_base(attrib, instances[lane]));
    fetch_generic_bases(attrib, data, &bases, inputs);
}

/// True when some triangle of a compact clip stream shares an outside frustum half-space.
fn clip_stream_frustum_reject(data: &[f32], stride: usize) -> bool {
    if stride < CLIP_HEADER_FLOATS {
        return false;
    }
    let count = data.len().checked_div(stride).unwrap_or(0);
    for triangle in 0..count / 3 {
        let base = triangle * 3 * stride;
        let code0 = clip_outcode_at(data, base);
        if code0 != 0
            && code0
                & clip_outcode_at(data, base + stride)
                & clip_outcode_at(data, base + stride * 2)
                != 0
        {
            return true;
        }
    }
    false
}

/// Stores a static draw's raw clip stream in the bounded clip cache.
#[inline(never)]
pub(super) fn store_clip_cache_entry(
    clip_verts: &ClipVerts,
    cache: &mut StaticClipCache,
    key: u128,
    indices: &[u32],
) {
    let data = clip_verts.flat();
    let stride = clip_verts.stride();
    let entry = ClipCacheEntry {
        key,
        clip: data.to_vec(),
        stride,
        indices: indices.to_vec(),
        frustum_reject: clip_stream_frustum_reject(data, stride),
        culled_key: None,
        culled: None,
    };
    cache.insert(entry);
}

/// Expands a deduped indexed stream into the clip cache's flat triangle form.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn store_clip_cache_indexed(
    unique_verts: &ClipVerts,
    slots: &[u32],
    unique_len: usize,
    group: usize,
    cache: &mut StaticClipCache,
    key: u128,
    indices: &[u32],
) {
    let data = unique_verts.flat();
    let stride = unique_verts.stride();
    let mut clip = Vec::new();
    if stride != 0 && group != 0 && unique_len != 0 && !slots.is_empty() {
        clip.reserve(group.saturating_mul(slots.len()).saturating_mul(stride));
        for instance in 0..group {
            let base = instance.saturating_mul(unique_len);
            for &slot in slots {
                let row = base.saturating_add(slot as usize);
                let at = row.saturating_mul(stride);
                if let Some(vertex) = data.get(at..at.saturating_add(stride)) {
                    clip.extend_from_slice(vertex);
                }
            }
        }
    }
    let frustum_reject = clip_stream_frustum_reject(&clip, stride);
    let entry = ClipCacheEntry {
        key,
        clip,
        stride,
        indices: indices.to_vec(),
        frustum_reject,
        culled_key: None,
        culled: None,
    };
    cache.insert(entry);
}

/// Copies the stream a newly culled cache entry draws from into `clip_verts`, so the
/// scratch buffer matches the rejected stream uncached draws would produce.
#[inline(never)]
pub(super) fn mirror_culled_scratch(
    clip_verts: &mut ClipVerts,
    entry: &ClipCacheEntry,
    stream: CachedClipStream,
    varying_slots: usize,
) {
    let data = match stream {
        CachedClipStream::Raw => entry.clip.as_slice(),
        CachedClipStream::Culled => entry.culled.as_deref().unwrap_or(entry.clip.as_slice()),
    };
    clip_verts.begin(varying_slots);
    clip_verts.flat_mut().extend_from_slice(data);
}

/// Culls a raw clip stream in place, mirroring the uncached triangle rejection.
pub(super) fn reject_triangle_flat(
    data: &mut Vec<f32>,
    stride: usize,
    state: &DrawState,
    height: u32,
) {
    if stride < CLIP_HEADER_FLOATS || height == 0 {
        return;
    }
    let count = data.len() / stride;
    if state.cull_mode == CullMode::FrontAndBack || state.viewport.w <= 0 || state.viewport.h <= 0 {
        data.clear();
        return;
    }
    let total = (count / 3) * 3 * stride;
    let mut write = 0usize;
    let mut run_start = 0usize;
    for triangle in 0..count / 3 {
        let base = triangle * 3 * stride;
        let rejected = triangle_rejected_at(
            state,
            height as f32,
            data,
            base,
            base + stride,
            base + stride * 2,
        );
        if rejected {
            if run_start < base {
                if write != run_start {
                    data.copy_within(run_start..base, write);
                }
                write += base - run_start;
            }
            run_start = base + 3 * stride;
        }
    }
    if run_start < total {
        if write != run_start {
            data.copy_within(run_start..total, write);
        }
        write += total - run_start;
    }
    data.truncate(write);
}

/// Drops a scratch allocation that a one-off draw grew past the retain cap.
pub(super) fn trim_scratch<T>(scratch: &mut Vec<T>) {
    if scratch.capacity().saturating_mul(size_of::<T>()) > MAX_RETAINED_SCRATCH_BYTES {
        scratch.clear();
        scratch.shrink_to_fit();
    }
}

/// Drops an oversized compact-vertex scratch, matching `trim_scratch` for `ClipVerts`.
pub(super) fn trim_clip_verts(scratch: &mut ClipVerts) {
    if scratch.capacity_bytes() > MAX_RETAINED_SCRATCH_BYTES {
        scratch.clear();
        scratch.flat_mut().shrink_to_fit();
    }
}

/// Relative margin a frustum-plane test must clear, so f32 rounding in the projection cannot
/// turn an outside vertex into a pixel at the boundary.
pub(super) const CLIP_REJECT_MARGIN: f32 = 1e-6;

/// One bit per frustum half-space this vertex is strictly outside of.
pub(super) fn clip_outcode(x: f32, y: f32, z: f32, w: f32) -> u8 {
    let axis = |a: f32, b: f32| {
        let eps = -CLIP_REJECT_MARGIN * (a.abs() + b.abs());
        (a + b < eps, b - a < eps)
    };
    let (x0, x1) = axis(x, w);
    let (y0, y1) = axis(y, w);
    let (z0, z1) = axis(z, w);
    u8::from(x0)
        | (u8::from(x1) << 1)
        | (u8::from(y0) << 2)
        | (u8::from(y1) << 3)
        | (u8::from(z0) << 4)
        | (u8::from(z1) << 5)
}

/// Four lanes of `clip_outcode`, bit-identical to the scalar test.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn clip_outcode_lane4(x: Lane4, y: Lane4, z: Lane4, w: Lane4) -> [u8; 4] {
    let margin = Lane4::splat_f32(-CLIP_REJECT_MARGIN);
    let axis = |a: Lane4, b: Lane4| {
        let eps = a.abs().add(b.abs()).mul(margin);
        (a.add(b).lt(eps).bitmask(), b.sub(a).lt(eps).bitmask())
    };
    let (x0, x1) = axis(x, w);
    let (y0, y1) = axis(y, w);
    let (z0, z1) = axis(z, w);
    (spread_lane_mask(x0)
        | (spread_lane_mask(x1) << 1)
        | (spread_lane_mask(y0) << 2)
        | (spread_lane_mask(y1) << 3)
        | (spread_lane_mask(z0) << 4)
        | (spread_lane_mask(z1) << 5))
        .to_le_bytes()
}

/// Moves lane `k` of a four-lane mask to bit 0 of byte `k`, leaving five spare bits per lane.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn spread_lane_mask(mask: u32) -> u32 {
    // The multiplier carries `2^(7 * k)`, so bit `k` lands on `8 * k`; the AND drops the
    // products of the other set bits.
    mask.wrapping_mul(0x0020_4081) & 0x0101_0101
}

/// Outcode of the four clip floats at `at`, or 0 when the slice is short.
#[inline]
pub(super) fn clip_outcode_at(data: &[f32], at: usize) -> u8 {
    match data.get(at..at + 4) {
        Some(&[x, y, z, w]) => clip_outcode(x, y, z, w),
        _ => 0,
    }
}

/// Outcode of one clip row; every clip stride carries the four clip floats.
#[inline]
pub(super) fn clip_outcode_row<const STRIDE: usize>(row: &[f32; STRIDE]) -> u8 {
    const { assert!(STRIDE >= 4) };
    clip_outcode(row[0], row[1], row[2], row[3])
}

/// Computes the outcode of every unique vertex of one instance into `codes`.
#[inline]
pub(super) fn fill_vertex_outcodes(
    flat: &[f32],
    base_vertex: usize,
    stride: usize,
    codes: &mut [u8],
) {
    for (vertex, code) in codes.iter_mut().enumerate() {
        *code = clip_outcode_at(flat, (base_vertex + vertex) * stride);
    }
}

/// True when the triangle is dropped, using outcodes already computed for its vertices.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn triangle_rejected_codes(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
    code0: u8,
    code1: u8,
    code2: u8,
) -> bool {
    if code0 & code1 & code2 != 0 {
        return true;
    }
    state.cull_mode != CullMode::None && triangle_culled_at(state, height, data, at0, at1, at2)
}

/// Culls a triangle whose three vertices share no outside half-space, matching the rasterizer's
/// projected winding test. A triangle with any vertex at or behind the eye is kept.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub(super) fn triangle_culled_at(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
) -> bool {
    let viewport = state.viewport;
    let mut screen = [[0.0f32; 2]; 3];
    for (corner, out) in screen.iter_mut().enumerate() {
        let at = match corner {
            0 => at0,
            1 => at1,
            _ => at2,
        };
        let Some(&[px, py, _, pw]) = data.get(at..at + 4) else {
            return false;
        };
        // A vertex at or behind the eye has no meaningful projected winding.
        if !(pw > 0.0) {
            return false;
        }
        let inv_w = 1.0 / pw;
        let nx = px * inv_w;
        let ny = py * inv_w;
        out[0] = viewport.x as f32 + (nx * 0.5 + 0.5) * viewport.w as f32;
        out[1] = height - (viewport.y as f32 + (ny * 0.5 + 0.5) * viewport.h as f32);
    }
    // f64 differences, as in the rasterizer: near-eye `w` overflows f32 products.
    let area = (screen[1][0] as f64 - screen[0][0] as f64)
        * (screen[2][1] as f64 - screen[0][1] as f64)
        - (screen[1][1] as f64 - screen[0][1] as f64) * (screen[2][0] as f64 - screen[0][0] as f64);
    if !area.is_finite() || area == 0.0 {
        // The rasterizer drops a zero-area triangle for every winding, so rejecting here
        // would only change which stage drops it. Leave it, keeping the tests' vertex
        // count a property of the draw rather than of its geometry.
        return false;
    }
    let front = match state.front_face {
        FrontFace::Ccw => area < 0.0,
        FrontFace::Cw => area > 0.0,
    };
    match state.cull_mode {
        CullMode::None => false,
        CullMode::Front => front,
        CullMode::Back => !front,
        CullMode::FrontAndBack => true,
    }
}

/// Cull plan fused into triangle expansion, matching `reject_triangle_verts`.
#[derive(Clone, Copy)]
pub(super) enum TriangleCull<'a> {
    /// No rejection: keep every vertex, including trailing partial primitives.
    None,
    /// Drop the whole draw: culling removes every triangle.
    RejectAll,
    /// Reject individual triangles with the same frustum and winding tests.
    Test { state: &'a DrawState, height: f32 },
}

impl<'a> TriangleCull<'a> {
    /// Selects the culling `reject_triangle_verts` would apply at this stride and height.
    pub(super) fn for_draw(state: &'a DrawState, height: u32, stride: usize) -> Self {
        if stride < CLIP_HEADER_FLOATS || height == 0 {
            return Self::None;
        }
        if state.cull_mode == CullMode::FrontAndBack
            || state.viewport.w <= 0
            || state.viewport.h <= 0
        {
            return Self::RejectAll;
        }
        Self::Test {
            state,
            height: height as f32,
        }
    }
}

/// True when the triangle at `at0..at2` is dropped by the same tests as `reject_triangle_verts`.
#[inline]
pub(super) fn triangle_rejected_at(
    state: &DrawState,
    height: f32,
    data: &[f32],
    at0: usize,
    at1: usize,
    at2: usize,
) -> bool {
    let code0 = clip_outcode_at(data, at0);
    if code0 != 0 {
        let code1 = clip_outcode_at(data, at1);
        if code1 != 0 {
            let code2 = clip_outcode_at(data, at2);
            if code0 & code1 & code2 != 0 {
                return true;
            }
        }
    }
    state.cull_mode != CullMode::None && triangle_culled_at(state, height, data, at0, at1, at2)
}

/// Yields the next `(start, end)` chunk of `len` indices and advances `off` past it.
/// Triangles, lines and points advance by whole primitives; a strip overlaps the boundary
/// vertices so topology and winding carry over, and a fan or loop is never split.
pub(super) fn next_draw_chunk(
    primitive: PrimitiveMode,
    len: usize,
    chunk: usize,
    off: &mut usize,
) -> Option<(usize, usize)> {
    let start = *off;
    if start >= len {
        return None;
    }
    let end = match primitive {
        PrimitiveMode::Triangles | PrimitiveMode::Lines | PrimitiveMode::Points => {
            let stride = match primitive {
                PrimitiveMode::Triangles => 3,
                PrimitiveMode::Lines => 2,
                _ => 1,
            };
            let valid = (len / stride) * stride;
            if start >= valid {
                *off = len;
                return None;
            }
            (start + (chunk / stride).max(1) * stride).min(valid)
        }
        // An even advance keeps every chunk's first triangle on the original parity.
        PrimitiveMode::TriangleStrip => {
            (start + (chunk.saturating_sub(2) & !1).max(2) + 2).min(len)
        }
        PrimitiveMode::LineStrip => (start + chunk.saturating_sub(1).max(1) + 1).min(len),
        PrimitiveMode::TriangleFan | PrimitiveMode::LineLoop => len,
    };
    *off = if end >= len {
        len
    } else {
        match primitive {
            PrimitiveMode::TriangleStrip => end - 2,
            PrimitiveMode::LineStrip => end - 1,
            _ => end,
        }
    };
    Some((start, end))
}

/// Compacts the raw vertices appended since `finalized`, dropping rejected triangles and
/// leaving at most two trailing vertices for the next batch.
pub(super) fn cull_triangle_batch(
    out: &mut ClipVerts,
    cull: TriangleCull<'_>,
    finalized: &mut usize,
) {
    let TriangleCull::Test { state, height } = cull else {
        return;
    };
    let stride = out.stride();
    if stride < CLIP_HEADER_FLOATS {
        return;
    }
    let data = out.flat_mut();
    let start = *finalized / stride;
    let total = data.len() / stride;
    let avail = total.saturating_sub(start);
    let triangles = avail / 3;
    let mut write = start;
    for tri in 0..triangles {
        let base = start + tri * 3;
        let at0 = base * stride;
        let at1 = at0 + stride;
        let at2 = at1 + stride;
        if triangle_rejected_at(state, height, data, at0, at1, at2) {
            continue;
        }
        let write_at = write * stride;
        if write != base {
            data.copy_within(at0..at0 + 3 * stride, write_at);
        }
        write += 3;
    }
    let leftover = avail - triangles * 3;
    let tail = (start + triangles * 3) * stride;
    let tail_write = write * stride;
    if leftover > 0 && tail_write != tail {
        data.copy_within(tail..tail + leftover * stride, tail_write);
    }
    write += leftover;
    data.truncate(write * stride);
    *finalized = (write - leftover) * stride;
}

/// Shades `group` consecutive instances over one shared vertex list, packing up to 16
/// `(vertex, instance)` lanes per run. Used for raw indices and for deduped unique vertices.
/// The plan is reborrowed per batch, which is `Option::as_deref_mut` on the same type.
#[allow(clippy::too_many_arguments, clippy::needless_option_as_deref)]
/// Takes the next `len` outcode bytes from a rolling slice, leaving the rest for later batches.
pub(super) fn take_outcode_slice<'a>(
    outcodes: &'a mut Option<&mut [u8]>,
    len: usize,
) -> Option<&'a mut [u8]> {
    let slice = outcodes.take()?;
    if slice.len() < len {
        return None;
    }
    let (head, tail) = slice.split_at_mut(len);
    *outcodes = Some(tail);
    Some(head)
}

/// Classifies the lane runs of a periodic index stream once per pattern, not once per batch.
/// A batch reads the 16 lanes at global lane `16 * batch` of `vertices` repeated, so the lane
/// indices repeat with period `len / gcd(len, 16)`. Only full batches of a stream that repeats
/// within `MAX_LANE_PATTERNS` are cached; the padded tail batch is classified directly.
pub(super) struct LanePattern {
    pub(super) period: usize,
    pub(super) seen: usize,
    pub(super) runs: [LaneRuns; MAX_LANE_PATTERNS],
}

/// Lane patterns one instanced draw caches, enough for the small meshes that dominate draws.
pub(super) const MAX_LANE_PATTERNS: usize = 16;

impl LanePattern {
    pub(super) fn new(len: usize, group: u32) -> Self {
        let periodic = len > 0 && (len as u64).saturating_mul(u64::from(group)) % 16 == 0;
        let period = if periodic {
            (1..=MAX_LANE_PATTERNS)
                .find(|period| (period * 16) % len == 0)
                .unwrap_or(0)
        } else {
            0
        };
        Self {
            period,
            seen: 0,
            runs: [LaneRuns::GENERAL; MAX_LANE_PATTERNS],
        }
    }

    /// Runs of the next full batch, classified the first time its pattern comes round.
    pub(super) fn classify(&mut self, indices: &[u32; 16]) -> LaneRuns {
        if self.period == 0 {
            return LaneRuns::classify(indices);
        }
        let slot = self.seen % self.period;
        if self.seen < self.period {
            if let Some(runs) = self.runs.get_mut(slot) {
                *runs = LaneRuns::classify(indices);
            }
        }
        self.seen = self.seen.saturating_add(1);
        self.runs
            .get(slot)
            .copied()
            .unwrap_or_else(|| LaneRuns::classify(indices))
    }
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
#[allow(clippy::too_many_arguments)]
pub(super) fn shade_packed_instances(
    vm: &mut ShaderVm,
    per_vertex: &[ResolvedAttrib],
    per_instance: &[ResolvedAttrib],
    data_slices: &[&[u8]; MAX_VERTEX_ATTRIBS],
    shader: &CompiledShader,
    uniforms: &[f32],
    samplers: &BoundSamplers<'_>,
    mut plan: Option<&mut VsFastPlan>,
    vertices: &[u32],
    first_instance: u32,
    group: u32,
    inputs: &mut [Lane16; MAX_ATTRIB_SLOTS],
    outputs: &mut [Lane16],
    varying_slots: usize,
    out: &mut ClipVerts,
    cull: TriangleCull<'_>,
    mut outcodes: Option<&mut [u8]>,
) -> u32 {
    let mut lane_indices = [0u32; 16];
    let mut lane_instances = [0u32; 16];
    let mut filled = 0usize;
    let mut batches = 0u32;
    let mut finalized = 0usize;
    let mut pattern = LanePattern::new(vertices.len(), group);
    for k in 0..group {
        let instance_id = first_instance.wrapping_add(k);
        let mut offset = 0;
        while offset < vertices.len() {
            let take = (16 - filled).min(vertices.len() - offset);
            let slice = vertices
                .get(offset..offset.saturating_add(take))
                .unwrap_or(&[]);
            let end = filled + slice.len();
            if let Some(lane_idx) = lane_indices.get_mut(filled..end) {
                if let Some(lane_ins) = lane_instances.get_mut(filled..end) {
                    for ((idx, inst), &index) in lane_idx
                        .iter_mut()
                        .zip(lane_ins.iter_mut())
                        .zip(slice.iter())
                    {
                        *idx = index;
                        *inst = instance_id;
                    }
                }
            }
            filled = end;
            offset += take;
            if filled == 16 {
                let runs = pattern.classify(&lane_indices);
                shade_batch(
                    vm,
                    per_vertex,
                    per_instance,
                    data_slices,
                    shader,
                    uniforms,
                    samplers,
                    plan.as_deref_mut(),
                    &lane_indices,
                    &lane_instances,
                    runs,
                    16,
                    inputs,
                    outputs,
                    varying_slots,
                    out,
                    take_outcode_slice(&mut outcodes, 16),
                );
                if matches!(cull, TriangleCull::Test { .. }) {
                    cull_triangle_batch(out, cull, &mut finalized);
                }
                batches = batches.wrapping_add(1);
                filled = 0;
            }
        }
    }
    if filled > 0 {
        let last = filled.saturating_sub(1);
        let last_index = lane_indices.get(last).copied().unwrap_or(0);
        let last_instance = lane_instances.get(last).copied().unwrap_or(0);
        if let Some(tail) = lane_indices.get_mut(filled..) {
            tail.fill(last_index);
        }
        if let Some(tail) = lane_instances.get_mut(filled..) {
            tail.fill(last_instance);
        }
        shade_batch(
            vm,
            per_vertex,
            per_instance,
            data_slices,
            shader,
            uniforms,
            samplers,
            plan,
            &lane_indices,
            &lane_instances,
            // The padded tail is not part of the periodic stream, so classify it directly.
            LaneRuns::classify(&lane_indices),
            filled,
            inputs,
            outputs,
            varying_slots,
            out,
            take_outcode_slice(&mut outcodes, filled),
        );
        if matches!(cull, TriangleCull::Test { .. }) {
            cull_triangle_batch(out, cull, &mut finalized);
        }
        batches = batches.wrapping_add(1);
    }
    if matches!(cull, TriangleCull::Test { .. }) {
        out.flat_mut().truncate(finalized);
    }
    batches
}

/// Maps a GL internal format (falling back to the client format) to storage.
pub(super) fn internal_tex_format(internal_fmt: u32, format: u32) -> TexFormat {
    if let Some(fmt) = TexFormat::from_gl(internal_fmt) {
        return fmt;
    }
    // Unsized legacy formats are not in `TexFormat::from_gl`; map them to their storage.
    match internal_fmt {
        constants::RED => TexFormat::R8,
        constants::RG => TexFormat::Rg8,
        constants::RGB => TexFormat::Rgb8,
        constants::RGBA => TexFormat::Rgba8,
        constants::ALPHA => TexFormat::Alpha8,
        constants::LUMINANCE => TexFormat::Luminance8,
        constants::LUMINANCE_ALPHA => TexFormat::LuminanceAlpha8,
        constants::DEPTH_COMPONENT => TexFormat::Depth32F,
        constants::DEPTH_STENCIL => TexFormat::Depth24Stencil8,
        _ => TexFormat::from_gl(format).unwrap_or(TexFormat::Rgba8),
    }
}

/// Builds the per-location table and the packed name slab a linked program retains.
#[inline(never)]
pub(super) fn build_locations(
    compiled: &CompiledProgram,
) -> (Vec<UniformLocationEntry>, StringSlab) {
    let mut locations = Vec::new();
    let mut names: Vec<(String, i32)> = Vec::new();
    let mut blocks: Vec<String> = Vec::new();
    for uniform in &compiled.uniforms {
        if let Some(block) = &uniform.block_name {
            if !blocks.iter().any(|name| name == block) {
                blocks.push(block.clone());
            }
            // WebGL 2 returns `null` for named uniform-block members.
            continue;
        }
        let array_len = uniform.array_len.max(1) as usize;
        let scalar = uniform.ty.scalar_count();
        let stride = if uniform.array_stride > 0 {
            uniform.array_stride as usize
        } else {
            scalar
        };
        for index in 0..array_len {
            let delta = (index * stride) as u16;
            let is_sampler = uniform.ty.is_sampler();
            let is_bool = is_bool_type(uniform.ty);
            let entry = UniformLocationEntry {
                vs_offset: if is_sampler {
                    None
                } else {
                    uniform.vs_offset.map(|offset| offset + delta)
                },
                fs_offset: if is_sampler {
                    None
                } else {
                    uniform.fs_offset.map(|offset| offset + delta)
                },
                remaining: (array_len - index) * scalar,
                is_sampler,
                is_bool,
                is_array: uniform.is_array || array_len > 1,
                ty: uniform.ty,
                vs_sampler_slot: if is_sampler {
                    uniform
                        .vs_sampler
                        .map(|slot| slot.wrapping_add(index as u8))
                } else {
                    None
                },
                fs_sampler_slot: if is_sampler {
                    uniform
                        .fs_sampler
                        .map(|slot| slot.wrapping_add(index as u8))
                } else {
                    None
                },
            };
            let location = locations.len() as i32;
            if uniform.is_array || array_len > 1 {
                names.push((format!("{}[{}]", uniform.name, index), location));
                if index == 0 {
                    // WebGL resolves the bare array name and `name[0]` to element zero.
                    names.push((uniform.name.clone(), location));
                }
            } else {
                names.push((uniform.name.clone(), location));
            }
            locations.push(entry);
        }
    }
    (locations, StringSlab::build(names, blocks))
}

/// Collects the distinct slots one stage reads, in location order, with their linked targets
/// and sampler type classes.
#[inline(never)]
pub(super) fn collect_stage_slots(
    locations: &[UniformLocationEntry],
    targets: &[TextureTarget; MAX_SAMPLERS],
    slot_of: impl Fn(&UniformLocationEntry) -> Option<u8>,
) -> (Vec<u8>, Vec<TextureTarget>, Vec<SamplerTypeClass>) {
    let mut slots: Vec<u8> = Vec::new();
    let mut resolved: Vec<TextureTarget> = Vec::new();
    let mut classes: Vec<SamplerTypeClass> = Vec::new();
    for entry in locations {
        let Some(slot) = slot_of(entry) else { continue };
        if slots.contains(&slot) {
            continue;
        }
        slots.push(slot);
        resolved.push(
            targets
                .get(slot as usize)
                .copied()
                .unwrap_or(TextureTarget::Tex2D),
        );
        classes.push(sampler_type_class(entry.ty));
    }
    (slots, resolved, classes)
}
