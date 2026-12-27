// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Context construction, lifecycle, limits, and fixed-function queries.

use super::msaa;
use super::prelude::*;

/// WebGL 2 default-framebuffer attachment object type (0x8218), absent from the constants table.
const FRAMEBUFFER_DEFAULT: u32 = 0x8218;

/// Formats exposed through `COMPRESSED_TEXTURE_FORMATS` for the enabled extensions.
fn compressed_texture_formats(ext: &EnabledExtensions) -> Vec<u32> {
    let mut formats = Vec::new();
    if ext.webgl_compressed_texture_s3tc {
        formats.extend_from_slice(&[
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT3_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
        ]);
    }
    if ext.webgl_compressed_texture_s3tc_srgb {
        formats.extend_from_slice(&[
            constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT,
        ]);
    }
    if ext.ext_texture_compression_rgtc {
        formats.extend_from_slice(&[
            constants::COMPRESSED_RED_RGTC1_EXT,
            constants::COMPRESSED_SIGNED_RED_RGTC1_EXT,
            constants::COMPRESSED_RED_GREEN_RGTC2_EXT,
            constants::COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT,
        ]);
    }
    formats
}

/// Cached index range, restart presence, and sequentiality of the staged decoded indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) struct IndexScratchMeta {
    pub(super) range: Option<(u64, u64)>,
    pub(super) has_restart: bool,
    pub(super) sequential: bool,
}

/// Complete WebGL 1 & WebGL 2 context: objects, bindings, fixed-function state, and draws.
pub struct GlContext {
    pub(super) api: GlApi,
    /// Canvas size the page asked for; `default_target` may be smaller (display-box cap).
    pub(super) logical_width: u32,
    pub(super) logical_height: u32,
    /// CSS box the canvas is displayed in, when the shim reported one.
    pub(super) display_size: Option<(u32, u32)>,
    pub(super) max_memory_bytes: usize,
    /// Opt-in quality/performance knobs; `GlQuality::exact()` by default.
    pub(super) quality: GlQuality,
    /// Extensions enabled through `getExtension`, defaulting to none.
    pub(super) enabled_extensions: EnabledExtensions,
    /// O(1) retained-byte counter, updated on every allocation and release.
    pub(super) memory_bytes: usize,
    pub(super) alpha: bool,
    /// Requested `antialias` attribute; a multisampled default framebuffer rejects blits
    /// into it even though the software backbuffer stores one sample.
    pub(super) antialias: bool,
    pub(super) premultiplied_alpha: bool,
    pub(super) preserve_drawing_buffer: bool,
    pub(super) default_target: Box<RenderTarget>,
    /// Storage format of the default drawing buffer's color plane.
    pub(super) default_target_format: ColorFormat,
    /// Multisample slices for an antialiased default drawing buffer; empty otherwise.
    pub(super) default_msaa_slices: Vec<RenderTarget>,
    pub(super) dirty: bool,
    pub(super) error: u32,
    pub(super) next_id: u32,
    pub(super) buffers: IdMap<BufferObject>,
    pub(super) textures: IdMap<Texture>,
    pub(super) samplers: IdMap<SamplerState>,
    pub(super) renderbuffers: IdMap<RenderbufferObject>,
    pub(super) framebuffers: IdMap<FramebufferObject>,
    /// Per-texture mask of zeroed mip levels, plus the `texStorage` immutable bit.
    pub(super) texture_zero_levels: IdMap<u64>,
    /// FBOs with a nonzero `fbo_dirty_mask`, so a draw syncs only sampled attachments.
    pub(super) dirty_fbos: Vec<u32>,
    pub(super) vaos: IdMap<VertexArray>,
    pub(super) shaders: IdMap<ShaderObject>,
    /// Boxed so a hash bucket stores a pointer instead of the whole program object.
    pub(super) programs: IdMap<Box<ProgramObject>>,
    pub(super) bound_array_buffer: u32,
    pub(super) bound_uniform_buffer: u32,
    pub(super) bound_copy_read_buffer: u32,
    pub(super) bound_copy_write_buffer: u32,
    pub(super) bound_pixel_pack_buffer: u32,
    pub(super) bound_pixel_unpack_buffer: u32,
    pub(super) bound_transform_feedback_buffer: u32,
    /// Transform feedback objects, with id `0` always present as the default object.
    pub(super) transform_feedbacks: IdMap<TfObject>,
    /// Buffer ids whose deletion was deferred because a transform feedback object still holds them.
    pub(super) deferred_deleted_buffers: Vec<u32>,
    pub(super) bound_transform_feedback: u32,
    pub(super) tf_primitives_written_counter: u64,
    pub(super) tf_query_active: bool,
    pub(super) tf_query_result: u64,
    /// Staged clip stream of the current draw's transform-feedback capture, reused across draws.
    pub(super) tf_staged_clip: Vec<f32>,
    /// `(start, vertex_count, instance_count, stride)` groups inside `tf_staged_clip`.
    pub(super) tf_staged_groups: Vec<(usize, usize, usize, usize)>,
    pub(super) samples_passed_counter: u64,
    pub(super) occlusion_query_active: bool,
    pub(super) occlusion_query_target: u32,
    pub(super) occlusion_query_result: u64,
    pub(super) ubo_bindings: Box<[Option<UboBinding>]>,
    /// Bumped by every change that can alter a program's uniform-block inputs.
    pub(super) ubo_generation: u64,
    pub(super) bound_vao: u32,
    /// Generic vertex attribute values; context state shared across all vertex arrays.
    pub(super) generic_attribs: [[f32; 4]; MAX_VERTEX_ATTRIBS],
    /// Base type class each generic attribute was last set with (`vertexAttrib*`).
    pub(super) generic_classes: [AttribClass; MAX_VERTEX_ATTRIBS],
    /// `UNPACK_COLORSPACE_CONVERSION_WEBGL` selection.
    pub(super) unpack_colorspace: u32,
    pub(super) bound_read_fbo: u32,
    pub(super) bound_draw_fbo: u32,
    /// `DRAW_BUFFER0` of the default framebuffer (`Some(0)` = `BACK`, `None` = `NONE`).
    pub(super) default_draw_buffer: Option<usize>,
    /// `READ_BUFFER` of the default framebuffer, which has no `FramebufferObject`.
    pub(super) default_read_buffer: ReadBuffer,
    pub(super) bound_renderbuffer: u32,
    pub(super) bound_textures: [u32; MAX_TEXTURE_UNITS],
    /// `TEXTURE_CUBE_MAP` bindings, tracked separately from `TEXTURE_2D` per unit.
    pub(super) bound_textures_cube: [u32; MAX_TEXTURE_UNITS],
    /// `TEXTURE_2D_ARRAY` bindings, tracked separately from 2D/cube per unit.
    pub(super) bound_textures_array: [u32; MAX_TEXTURE_UNITS],
    /// `TEXTURE_3D` bindings, tracked separately from 2D/cube per unit.
    pub(super) bound_textures_3d: [u32; MAX_TEXTURE_UNITS],
    pub(super) bound_samplers: [u32; MAX_TEXTURE_UNITS],
    pub(super) active_texture: u32,
    pub(super) current_program: Option<u32>,
    pub(super) cap_bits: u16,
    pub(super) viewport: [i32; 4],
    pub(super) scissor_box: [i32; 4],
    pub(super) color_mask: [bool; 4],
    pub(super) clear_color_value: [f32; 4],
    pub(super) clear_depth_value: f32,
    pub(super) clear_stencil_value: i32,
    /// Clamped `SAMPLE_COVERAGE_VALUE`; the rasterizer has no coverage mask, but state queries
    /// still observe it.
    pub(super) sample_coverage_value: f32,
    pub(super) sample_coverage_invert: bool,
    pub(super) depth_mask: bool,
    pub(super) depth_func: u32,
    pub(super) depth_range: [f32; 2],
    pub(super) stencil_state: StencilState,
    pub(super) blend_state: BlendState,
    pub(super) cull_mode: u32,
    pub(super) front_face: u32,
    pub(super) polygon_offset_factor: f32,
    pub(super) polygon_offset_units: f32,
    pub(super) line_width: f32,
    pub(super) unpack: UnpackParams,
    pub(super) pack_alignment: usize,
    pub(super) pack_row_length: usize,
    pub(super) pack_skip_pixels: usize,
    pub(super) pack_skip_rows: usize,
    /// Set by `force_context_loss`; every mutating and draw entry point short-circuits.
    pub(super) context_lost: bool,
    pub(super) rasterizer: One<Rasterizer>,
    /// Latest draw-state snapshot, filled before each draw so it never lives on the draw stack.
    pub(super) draw_state: DrawState,
    /// True when a render-state source changed since `draw_state` was last rebuilt.
    pub(super) draw_state_dirty: bool,
    /// Bound draw FBO `draw_state` was built for, since `framebuffers.rs` can rebind directly.
    pub(super) draw_state_fbo: u32,
    pub(super) vs_vm: One<ShaderVm>,
    pub(super) fs_vm: One<ShaderVm>,
    pub(super) vs_outputs: Vec<Lane16>,
    /// Compact clip vertices for the current pass: `5 + vary_stride` floats per vertex.
    pub(super) clip_verts: ClipVerts,
    /// Compact deduped unique vertices for the current instanced pass.
    pub(super) unique_verts: ClipVerts,
    /// Per-vertex frustum outcode for `unique_verts`, filled while shading when culling.
    pub(super) unique_outcodes: Vec<u8>,
    pub(super) used_verts: Vec<u32>,
    pub(super) remap: Vec<u32>,
    /// Generation stamp per `remap` slot, so a dense draw never clears the whole table.
    pub(super) remap_stamp: Vec<u32>,
    /// Open-addressed `(index, unique slot)` table for the high-span dedup path.
    pub(super) dedup_keys: Vec<u32>,
    pub(super) dedup_vals: Vec<u32>,
    /// Generation stamp per `dedup_keys` slot, replacing a full-table clear on every draw.
    pub(super) dedup_stamp: Vec<u32>,
    /// Generation counter shared by `remap_stamp` and `dedup_stamp`; 0 means never written.
    pub(super) dedup_gen: u32,
    /// Per-index unique slot, so every deduped draw reads it sequentially during expansion.
    pub(super) dedup_remapped: Vec<u32>,
    /// Last dense dedup input decoded for the active mapping, empty after a cache switch.
    pub(super) dedup_cached_indices: Vec<u32>,
    /// True while `used_verts` and `dedup_remapped` hold a reusable dense mapping.
    pub(super) dedup_cache_valid: bool,
    /// Identity of the active dense dedup input, when it came from a keyed draw.
    pub(super) dedup_cache_key: Option<IndexSlice>,
    /// Cross-draw dense dedup mappings keyed by element-buffer slice identity.
    pub(super) dedup_cache: DedupCache,
    /// Token of the active dense dedup mapping, so clip keys miss after a cache switch.
    pub(super) dedup_token: u64,
    /// Active attribute `(location, input slot)` pairs, expanded per matrix column.
    pub(super) active_locs: Vec<(u32, u32)>,
    /// `(program, link gen, VAO, VAO layout)` that built `active_locs` and `attribute_inst_mask`.
    pub(super) attribute_layout_key: Option<AttributeLayoutKey>,
    /// Per-instance attribute slot mask built with `attribute_layout_key`.
    pub(super) attribute_inst_mask: u64,
    /// `(program, link gen, VAO, VAO layout)` that built the resolved attribute tables.
    pub(super) resolved_attribs_key: Option<AttributeLayoutKey>,
    /// Per-vertex and per-instance counts in the resolved attribute tables.
    pub(super) resolved_attribs_counts: (usize, usize),
    pub(super) index_scratch: Vec<u32>,
    /// Source identity of the decoded indices in `index_scratch`, when it came from `read_indices`.
    pub(super) index_scratch_source: Option<IndexSource>,
    /// Cached index properties valid whenever `index_scratch_source` is `Some`.
    pub(super) index_scratch_meta: IndexScratchMeta,
    /// Reused 16-lane attribute inputs, so no draw builds them on stack.
    pub(super) attrib_inputs: Box<[Lane16]>,
    /// Reused resolved per-vertex and per-instance attribute tables.
    pub(super) per_vertex_attribs: Box<[ResolvedAttrib]>,
    pub(super) per_instance_attribs: Box<[ResolvedAttrib]>,
    /// Reused uniform-block copy plan and block bases for `sync_uniform_blocks`.
    pub(super) ubo_copies: Vec<UniformBlockCopy>,
    pub(super) vs_block_bases: Vec<u16>,
    pub(super) fs_block_bases: Vec<u16>,
    /// Reused transpose buffer for `uniform_matrix*fv` with `transpose = true`.
    pub(super) uniform_scratch: Vec<f32>,
    pub(super) last_vertex_batches: u32,
    /// `(program, uniform_gen)` of the last VS draw; `(0, 0)` means none.
    pub(super) last_vs_draw: (u32, u64),
    /// `(program, vs_uniform_gen)` the VS register file was last initialized for.
    pub(super) last_vs_gen: (u32, u64),
    /// The folded vertex plan and the `(program, vs_uniform_gen)` it was built for.
    pub(super) vs_plan: Option<VsPlanCache>,
    /// Reusable buffers a per-draw vertex-plan rebuild borrows instead of allocating.
    pub(super) vs_scratch: VsFastScratch,
    /// Monotonic write generation assigned to `BufferObject::version` on every write.
    pub(super) next_buffer_version: u64,
    /// Bumped on every successful link, so a clip-cache key misses after a relink.
    pub(super) program_link_gen: u64,
    /// Vertex-shader output of unchanged static draws, so a repeat draw skips the VS.
    pub(super) clip_cache: StaticClipCache,
    /// Test-only clip-cache hit count, proving a static frame reuses vertex output.
    #[cfg(test)]
    pub(super) clip_cache_hits: u64,
    /// Test-only full draw-state rebuild count, proving clean draws skip the rebuild.
    #[cfg(test)]
    pub(super) draw_state_refreshes: u64,
    /// Test-only decoded-index count, proving repeated draws reuse the staged indices.
    #[cfg(test)]
    pub(super) index_decodes: u64,
    /// Test-only index comparison count, proving keyed dedup skips scanning index bytes.
    #[cfg(test)]
    pub(super) index_matches: u64,
    /// Test-only FBO plane hydration copies, proving zero/clear/version skips retire work.
    #[cfg(test)]
    pub(super) fbo_hydrate_copies: u64,
    /// Test-only color plane syncs into their attachments, proving clean planes skip uploads.
    #[cfg(test)]
    pub(super) fbo_sync_color_uploads: u64,
    /// Test-only depth plane syncs into their attachments, proving read-only depth skips writeback.
    #[cfg(test)]
    pub(super) fbo_sync_depth_uploads: u64,
    /// Test-only fresh FBO target builds, proving attachment switches reuse targets.
    #[cfg(test)]
    pub(super) fbo_target_builds: u64,
    /// Test-only evicted FBO target count, proving inactive caps retain active chains.
    #[cfg(test)]
    pub(super) fbo_target_evictions: u64,
    /// Monotonic stamp assigned to an FBO target on bind or rebuild.
    pub(super) fbo_use_clock: u32,
}

/// One heap-allocated value built in place in a `Vec` buffer. Growing a one-element `Vec`
/// allocates before the value exists, so an outlined constructor writes straight into the heap
/// buffer instead of a stack temporary like `Box::new(T::new())` does.
pub(super) struct One<T>(Vec<T>);

impl<T> core::ops::Deref for One<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0[0]
    }
}

impl<T> core::ops::DerefMut for One<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0[0]
    }
}

impl GlContext {
    pub fn new(config: ContextConfig) -> Result<Self, &'static str> {
        let ContextConfig {
            width,
            height,
            api,
            depth,
            stencil,
            alpha,
            premultiplied_alpha,
            preserve_drawing_buffer,
            max_memory_bytes,
        } = config;
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            return Err("framebuffer dimensions exceed MAX_TARGET_DIM");
        }
        // Check the estimate before allocating so an oversized canvas never touches the heap.
        if target_byte_estimate(width, height, depth, stencil) > max_memory_bytes {
            return Err("framebuffer exceeds max_memory_bytes");
        }
        let mut default_target = Box::new(RenderTarget::new(width, height, depth, stencil)?);
        // The default vertex array is a live object too, so it shares the same budget.
        let default_vao_bytes = size_of::<VertexArray>();
        if default_target.byte_size().saturating_add(default_vao_bytes) > max_memory_bytes {
            return Err("framebuffer exceeds max_memory_bytes");
        }
        if !alpha {
            default_target.force_opaque_alpha();
        }
        let memory_bytes = default_target.byte_size().saturating_add(default_vao_bytes);
        let mut vaos = IdMap::default();
        vaos.insert(0, VertexArray::default());
        let mut transform_feedbacks = IdMap::default();
        transform_feedbacks.insert(0, TfObject::default());
        let rasterizer = Self::boxed_rasterizer(max_memory_bytes);
        Ok(Self {
            api,
            logical_width: width,
            logical_height: height,
            display_size: None,
            max_memory_bytes,
            quality: GlQuality::exact(),
            enabled_extensions: EnabledExtensions::default(),
            memory_bytes,
            alpha,
            antialias: false,
            premultiplied_alpha,
            preserve_drawing_buffer,
            default_target,
            default_target_format: ColorFormat::Rgba8,
            default_msaa_slices: Vec::new(),
            dirty: true,
            error: constants::NO_ERROR,
            next_id: 1,
            buffers: IdMap::default(),
            textures: IdMap::default(),
            samplers: IdMap::default(),
            renderbuffers: IdMap::default(),
            framebuffers: IdMap::default(),
            texture_zero_levels: IdMap::default(),
            dirty_fbos: Vec::new(),
            vaos,
            shaders: IdMap::default(),
            programs: IdMap::default(),
            bound_array_buffer: 0,
            bound_uniform_buffer: 0,
            bound_copy_read_buffer: 0,
            bound_copy_write_buffer: 0,
            bound_pixel_pack_buffer: 0,
            bound_pixel_unpack_buffer: 0,
            bound_transform_feedback_buffer: 0,
            transform_feedbacks,
            deferred_deleted_buffers: Vec::new(),
            bound_transform_feedback: 0,
            tf_primitives_written_counter: 0,
            tf_query_active: false,
            tf_query_result: 0,
            tf_staged_clip: Vec::new(),
            tf_staged_groups: Vec::new(),
            samples_passed_counter: 0,
            occlusion_query_active: false,
            occlusion_query_target: 0,
            occlusion_query_result: 0,
            ubo_bindings: vec![None; MAX_UBO_BINDINGS].into_boxed_slice(),
            ubo_generation: 1,
            bound_vao: 0,
            generic_attribs: [[0.0, 0.0, 0.0, 1.0]; MAX_VERTEX_ATTRIBS],
            generic_classes: [AttribClass::Float; MAX_VERTEX_ATTRIBS],
            unpack_colorspace: constants::BROWSER_DEFAULT_WEBGL,
            bound_read_fbo: 0,
            bound_draw_fbo: 0,
            default_draw_buffer: Some(0),
            default_read_buffer: ReadBuffer::Default,
            bound_renderbuffer: 0,
            bound_textures: [0; MAX_TEXTURE_UNITS],
            bound_textures_cube: [0; MAX_TEXTURE_UNITS],
            bound_textures_array: [0; MAX_TEXTURE_UNITS],
            bound_textures_3d: [0; MAX_TEXTURE_UNITS],
            bound_samplers: [0; MAX_TEXTURE_UNITS],
            active_texture: constants::TEXTURE0,
            current_program: None,
            cap_bits: Self::cap_bit_for(api, constants::DITHER).unwrap_or(0),
            viewport: [0, 0, width as i32, height as i32],
            scissor_box: [0, 0, width as i32, height as i32],
            color_mask: [true; 4],
            clear_color_value: [0.0; 4],
            clear_depth_value: 1.0,
            clear_stencil_value: 0,
            sample_coverage_value: 1.0,
            sample_coverage_invert: false,
            depth_mask: true,
            depth_func: constants::LESS,
            depth_range: [0.0, 1.0],
            stencil_state: StencilState::default(),
            blend_state: BlendState::default(),
            cull_mode: constants::BACK,
            front_face: constants::CCW,
            polygon_offset_factor: 0.0,
            polygon_offset_units: 0.0,
            line_width: 1.0,
            unpack: UnpackParams::default(),
            pack_alignment: 4,
            pack_row_length: 0,
            pack_skip_pixels: 0,
            pack_skip_rows: 0,
            context_lost: false,
            rasterizer,
            draw_state: DrawState::default(),
            draw_state_dirty: true,
            draw_state_fbo: 0,
            vs_vm: Self::boxed_shader_vm(),
            fs_vm: Self::boxed_shader_vm(),
            vs_outputs: Vec::new(),
            clip_verts: ClipVerts::new(),
            unique_verts: ClipVerts::new(),
            unique_outcodes: Vec::new(),
            used_verts: Vec::new(),
            remap: Vec::new(),
            remap_stamp: Vec::new(),
            dedup_keys: Vec::new(),
            dedup_vals: Vec::new(),
            dedup_stamp: Vec::new(),
            dedup_gen: 0,
            dedup_remapped: Vec::new(),
            dedup_cached_indices: Vec::new(),
            dedup_cache_valid: false,
            dedup_cache_key: None,
            dedup_cache: DedupCache::default(),
            dedup_token: 0,
            active_locs: Vec::new(),
            attribute_layout_key: None,
            attribute_inst_mask: 0,
            resolved_attribs_key: None,
            resolved_attribs_counts: (0, 0),
            index_scratch: Vec::new(),
            index_scratch_source: None,
            index_scratch_meta: IndexScratchMeta::default(),
            attrib_inputs: vec![Lane16::zero(); MAX_ATTRIB_SLOTS].into_boxed_slice(),
            per_vertex_attribs: vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS]
                .into_boxed_slice(),
            per_instance_attribs: vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS]
                .into_boxed_slice(),
            ubo_copies: Vec::new(),
            vs_block_bases: Vec::new(),
            fs_block_bases: Vec::new(),
            uniform_scratch: Vec::new(),
            last_vertex_batches: 0,
            last_vs_draw: (0, 0),
            last_vs_gen: (0, 0),
            vs_plan: None,
            vs_scratch: VsFastScratch::default(),
            next_buffer_version: 0,
            program_link_gen: 0,
            clip_cache: StaticClipCache::default(),
            #[cfg(test)]
            clip_cache_hits: 0,
            #[cfg(test)]
            draw_state_refreshes: 0,
            #[cfg(test)]
            index_decodes: 0,
            #[cfg(test)]
            index_matches: 0,
            #[cfg(test)]
            fbo_hydrate_copies: 0,
            #[cfg(test)]
            fbo_sync_color_uploads: 0,
            #[cfg(test)]
            fbo_sync_depth_uploads: 0,
            #[cfg(test)]
            fbo_target_builds: 0,
            #[cfg(test)]
            fbo_target_evictions: 0,
            fbo_use_clock: 0,
        })
    }

    /// Allocates a capped rasterizer directly in its heap buffer, off the caller's stack frame.
    #[inline(never)]
    pub(super) fn boxed_rasterizer(max_memory_bytes: usize) -> One<Rasterizer> {
        let ctor = core::hint::black_box(Rasterizer::new as fn() -> Rasterizer);
        let mut storage = Vec::with_capacity(1);
        storage.resize_with(1, ctor);
        let mut rasterizer = One(storage);
        rasterizer.set_max_scratch_bytes(max_memory_bytes);
        rasterizer
    }

    /// Allocates a fresh shader VM directly in its heap buffer, off the caller's stack frame.
    #[inline(never)]
    pub(super) fn boxed_shader_vm() -> One<ShaderVm> {
        let ctor = core::hint::black_box(ShaderVm::new as fn() -> ShaderVm);
        let mut storage = Vec::with_capacity(1);
        storage.resize_with(1, ctor);
        One(storage)
    }

    pub(super) fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    pub(super) fn set_error(&mut self, code: u32) {
        if self.error == constants::NO_ERROR {
            self.error = code;
        }
    }

    /// Invalidates every program's cached uniform-block copy.
    pub(super) fn bump_ubo_generation(&mut self) {
        self.ubo_generation = self.ubo_generation.wrapping_add(1).max(1);
    }

    /// Assigns `id` a fresh write generation, so a clip-cache key misses after the write.
    pub(super) fn bump_buffer_version(&mut self, id: u32) {
        self.next_buffer_version = self.next_buffer_version.wrapping_add(1).max(1);
        let version = self.next_buffer_version;
        if let Some(buffer) = self.buffers.get_mut(&id) {
            buffer.version = version;
        }
    }

    /// Bumps the UBO generation only when `id` can feed a uniform block.
    pub(super) fn note_buffer_mutation(&mut self, id: u32, target: u32) {
        let bound_ubo = self
            .ubo_bindings
            .iter()
            .flatten()
            .any(|binding| binding.id == id);
        if target == constants::UNIFORM_BUFFER || bound_ubo {
            self.bump_ubo_generation();
        }
        let element = target == constants::ELEMENT_ARRAY_BUFFER
            || self
                .buffers
                .get(&id)
                .is_some_and(|buffer| buffer.bound_kind == Some(BufferTargetKind::Element));
        if element {
            self.dedup_cache.drop_buffer(id);
        }
    }

    /// Marks one mip level of `id` as all zero or no longer known zero.
    #[inline(never)]
    pub(super) fn set_texture_level_zero(&mut self, id: u32, level: usize, zero: bool) {
        if level >= MAX_TEXTURE_MIP_LEVELS {
            return;
        }
        if let Some(slot) = self.texture_zero_levels.get_mut(&id) {
            if zero {
                *slot |= 1u64 << level;
            } else {
                *slot &= !(1u64 << level);
            }
        }
    }

    /// Replaces the whole zero-level mask of `id` after a storage or mipmap change.
    #[inline(never)]
    pub(super) fn set_texture_zero_levels(&mut self, id: u32, levels: usize, zero: bool) {
        let mask: u64 = if !zero {
            0
        } else if levels >= MAX_TEXTURE_MIP_LEVELS {
            (1u64 << MAX_TEXTURE_MIP_LEVELS) - 1
        } else if levels == 0 {
            0
        } else {
            (1u64 << levels) - 1
        };
        if let Some(slot) = self.texture_zero_levels.get_mut(&id) {
            *slot = (*slot & TEXTURE_IMMUTABLE_BIT) | mask;
        }
    }

    /// Marks `id` as `texStorage` immutable storage, which a level replacement must keep.
    pub(super) fn mark_texture_immutable(&mut self, id: u32) {
        if let Some(slot) = self.texture_zero_levels.get_mut(&id) {
            *slot |= TEXTURE_IMMUTABLE_BIT;
        }
    }

    pub(super) fn texture_is_immutable(&self, id: u32) -> bool {
        self.texture_zero_levels
            .get(&id)
            .is_some_and(|mask| mask & TEXTURE_IMMUTABLE_BIT != 0)
    }

    pub(super) fn texture_level_is_zero(&self, id: u32, level: usize) -> bool {
        level < MAX_TEXTURE_MIP_LEVELS
            && self
                .texture_zero_levels
                .get(&id)
                .is_some_and(|mask| mask & (1u64 << level) != 0)
    }

    /// True when an attachment's stored image is known to be all zero bytes.
    pub(super) fn attachment_is_zero(&self, attachment: Attachment) -> bool {
        match attachment {
            Attachment::Texture { id, level, .. } => {
                self.texture_level_is_zero(id, level.max(0) as usize)
            }
            Attachment::Renderbuffer { id } => {
                self.renderbuffers.get(&id).is_some_and(|rb| rb.zeroed)
            }
        }
    }

    #[inline(never)]
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), &'static str> {
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            self.set_error(constants::INVALID_VALUE);
            return Err("framebuffer dimensions exceed MAX_TARGET_DIM");
        }
        let (bw, bh) = self.backing_dimensions_for(width, height);
        if !self.default_target_fits(bw, bh) {
            self.set_error(constants::OUT_OF_MEMORY);
            return Err("framebuffer exceeds max_memory_bytes");
        }
        self.default_target_resize(bw, bh)?;
        // Canvas dimension assignment resets the drawing buffer even when the size is unchanged.
        let color = if self.alpha {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        self.default_target.clear_color(color, [true; 4], None);
        self.default_target.clear_depth(1.0, true, None);
        self.default_target.clear_stencil(0, 0xFF, None);
        self.dirty = true;
        self.clip_cache.clear();
        self.logical_width = width;
        self.logical_height = height;
        // Spec §2.2: resizing the drawing buffer preserves viewport and scissor boxes.
        self.draw_state_dirty = true;
        Ok(())
    }

    /// Reports the CSS box the canvas occupies, so a `clamp_to_display_box` context paints
    /// no more backing pixels than the box can show. `0` in either axis clears the cap.
    pub fn set_display_size(&mut self, width: u32, height: u32) {
        let previous = self.display_size;
        self.display_size = if width > 0 && height > 0 {
            Some((width, height))
        } else {
            None
        };
        if self.display_size != previous {
            self.draw_state_dirty = true;
        }
        let (bw, bh) = self.backing_dimensions();
        if (bw, bh) == (self.default_target.width, self.default_target.height) {
            return;
        }
        if self.default_target_resize(bw, bh).is_err() {
            // Keeping the previous cap leaves `display_size` and the backing plane in step.
            self.display_size = previous;
        }
    }

    /// Backing size the default drawing buffer should have for a `logical` canvas size.
    pub(super) fn backing_dimensions_for(&self, width: u32, height: u32) -> (u32, u32) {
        match self.display_size {
            Some((dw, dh)) if self.quality.clamp_to_display_box => {
                (width.min(dw).max(1), height.min(dh).max(1))
            }
            _ => (width, height),
        }
    }

    /// Backing size the default drawing buffer should have right now.
    pub(super) fn backing_dimensions(&self) -> (u32, u32) {
        self.backing_dimensions_for(self.logical_width, self.logical_height)
    }

    /// True when resizing the default drawing buffer to `(width, height)` fits the budget.
    pub(super) fn default_target_fits(&self, width: u32, height: u32) -> bool {
        self.default_target_fits_format(width, height, self.default_target_format)
    }

    /// True when the default drawing buffer at `(width, height)` with `format` fits the budget.
    pub(super) fn default_target_fits_format(
        &self,
        width: u32,
        height: u32,
        format: ColorFormat,
    ) -> bool {
        let old = self.default_target.byte_size().saturating_add(
            self.default_msaa_slices
                .iter()
                .map(RenderTarget::byte_size)
                .sum(),
        );
        let mut new = target_byte_estimate_with_bpp(
            width,
            height,
            format.bytes_per_pixel(),
            self.default_target.depth.is_some(),
            self.default_target.stencil.is_some(),
        );
        if self.antialias
            && width > 0
            && height > 0
            && (width as usize).saturating_mul(height as usize) <= msaa::DEFAULT_MSAA_MAX_PIXELS
        {
            new = new.saturating_mul(1 + MAX_SAMPLES as usize);
        }
        self.memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(new)
            <= self.max_memory_bytes
    }

    /// True while the default drawing buffer is small enough to hold four MSAA slices.
    pub(super) fn default_msaa_active(&self) -> bool {
        self.antialias
            && self.default_target.width > 0
            && self.default_target.height > 0
            && (self.default_target.width as usize)
                .saturating_mul(self.default_target.height as usize)
                <= msaa::DEFAULT_MSAA_MAX_PIXELS
    }

    /// Builds, clears, or drops the default drawing buffer's MSAA slices to match its state.
    pub(super) fn sync_default_msaa_slices(&mut self, clear_to_default: bool) {
        let old: usize = self
            .default_msaa_slices
            .iter()
            .map(RenderTarget::byte_size)
            .sum();
        if self.default_msaa_active() {
            let width = self.default_target.width;
            let height = self.default_target.height;
            let format = self.default_target_format;
            let has_depth = self.default_target.depth.is_some();
            let has_stencil = self.default_target.stencil.is_some();
            let matches = self.default_msaa_slices.len() == MAX_SAMPLES as usize
                && self.default_msaa_slices.iter().all(|slice| {
                    slice.width == width
                        && slice.height == height
                        && slice.depth.is_some() == has_depth
                        && slice.stencil.is_some() == has_stencil
                        && slice.colors[0].as_ref().map(ColorPlane::format) == Some(format)
                        && slice.colors[1..].iter().all(Option::is_none)
                });
            let color = if self.alpha {
                [0.0, 0.0, 0.0, 0.0]
            } else {
                [0.0, 0.0, 0.0, 1.0]
            };
            if matches {
                if clear_to_default {
                    for slice in &mut self.default_msaa_slices {
                        slice.clear_color(color, [true; 4], None);
                        slice.clear_depth(1.0, true, None);
                        slice.clear_stencil(0, 0xFF, None);
                    }
                }
            } else {
                let mut slices = Vec::with_capacity(MAX_SAMPLES as usize);
                for _ in 0..MAX_SAMPLES {
                    let Ok(mut slice) =
                        RenderTarget::with_colors(width, height, &[format], has_depth, has_stencil)
                    else {
                        self.default_msaa_slices.clear();
                        self.adjust_memory(old, 0);
                        return;
                    };
                    slice.clear_color(color, [true; 4], None);
                    slice.clear_depth(1.0, true, None);
                    slice.clear_stencil(0, 0xFF, None);
                    slices.push(slice);
                }
                self.default_msaa_slices = slices;
            }
        } else {
            self.default_msaa_slices.clear();
        }
        let new: usize = self
            .default_msaa_slices
            .iter()
            .map(RenderTarget::byte_size)
            .sum();
        self.adjust_memory(old, new);
    }

    /// Resolves the default drawing buffer's MSAA slices into its color attachment 0.
    pub(super) fn resolve_default_msaa(&mut self) {
        if self.default_msaa_slices.is_empty() {
            return;
        }
        let (width, height) = (self.default_target.width, self.default_target.height);
        for slice in &mut self.default_msaa_slices {
            slice.materialize_all();
        }
        let slices: Vec<&RenderTarget> = self.default_msaa_slices.iter().collect();
        let rect = [0, 0, width as i32, height as i32];
        self.default_target
            .resolve_color_from(&slices, 0, 0, rect, rect, None, !self.alpha, false);
    }

    /// Reallocates the drawing buffer with a sized internal format, halving large sizes to fit
    /// the budget as WebGL §2.2 allows instead of raising `OUT_OF_MEMORY`.
    pub fn set_drawing_buffer_storage(
        &mut self,
        gl_format: u32,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        let format = match gl_format {
            constants::RGBA8 | constants::RGB8 => ColorFormat::Rgba8,
            constants::SRGB8_ALPHA8 => ColorFormat::Srgb8Alpha8,
            constants::RGBA16F | constants::RGB16F => ColorFormat::Rgba32F,
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return Err("unsupported drawingBufferStorage format");
            }
        };
        if width > MAX_TARGET_DIM || height > MAX_TARGET_DIM {
            self.set_error(constants::INVALID_VALUE);
            return Err("framebuffer dimensions exceed MAX_TARGET_DIM");
        }
        let (logical_width, logical_height) = (width.max(1), height.max(1));
        let (mut bw, mut bh) = self.backing_dimensions_for(logical_width, logical_height);
        while (bw > 1 || bh > 1) && !self.default_target_fits_format(bw, bh, format) {
            bw = (bw / 2).max(1);
            bh = (bh / 2).max(1);
        }
        let has_depth = self.default_target.depth.is_some();
        let has_stencil = self.default_target.stencil.is_some();
        let mut target = RenderTarget::with_colors(bw, bh, &[format], has_depth, has_stencil)?;
        let color = [0.0, 0.0, 0.0, if self.alpha { 0.0 } else { 1.0 }];
        target.clear_color(color, [true; 4], None);
        target.clear_depth(1.0, true, None);
        target.clear_stencil(0, 0xFF, None);
        if !self.alpha {
            target.force_opaque_alpha();
        }
        let old = self.default_target.byte_size();
        let new = target.byte_size();
        *self.default_target = target;
        self.default_target_format = format;
        self.logical_width = logical_width;
        self.logical_height = logical_height;
        self.adjust_memory(old, new);
        self.sync_default_msaa_slices(true);
        self.dirty = true;
        self.draw_state_dirty = true;
        Ok(())
    }

    /// Reallocates the default drawing buffer, keeping the byte counter and alpha invariant.
    pub(super) fn default_target_resize(
        &mut self,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        let old = self.default_target.byte_size();
        self.default_target.resize(width, height)?;
        if !self.alpha {
            // The fresh plane is zero-filled, so restore the opaque invariant before any read.
            self.default_target.force_opaque_alpha();
        }
        let resized = self.default_target.byte_size();
        self.adjust_memory(old, resized);
        self.sync_default_msaa_slices(true);
        self.dirty = true;
        self.draw_state_dirty = true;
        Ok(())
    }

    pub fn framebuffer_rgba8(&self) -> &[u8] {
        self.default_target.primary_rgba8().unwrap_or(&[])
    }

    /// Straight RGBA8 copy of the default drawing buffer, quantizing a float plane when needed.
    pub fn copy_framebuffer_rgba8(&self) -> Option<Vec<u8>> {
        match self.default_target.colors[0].as_ref()? {
            ColorPlane::Rgba8(px) => Some(px.bytes.clone()),
            ColorPlane::Rgba32F(floats) => {
                let mut bytes = Vec::with_capacity(floats.len());
                for &value in floats.iter() {
                    let quantized = if value.is_nan() {
                        0.0
                    } else {
                        value.clamp(0.0, 1.0)
                    };
                    bytes.push((quantized * 255.0 + 0.5) as u8);
                }
                Some(bytes)
            }
        }
    }

    /// Backing size of the default drawing buffer, matching `framebuffer_rgba8()` length.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.default_target.width, self.default_target.height)
    }

    /// Canvas size the page asked for, which is also the coordinate space of viewport and
    /// scissor boxes; it differs from `dimensions()` only under a display-box cap.
    pub fn logical_dimensions(&self) -> (u32, u32) {
        (self.logical_width, self.logical_height)
    }

    /// Installs the quality knobs, propagating the raster toggle immediately.
    pub fn set_quality(&mut self, quality: GlQuality) {
        self.quality = quality;
        self.rasterizer.set_vrs_2x2(quality.vrs_2x2);
    }

    /// Records the requested `antialias` context attribute and syncs default MSAA slices.
    pub fn set_antialias(&mut self, antialias: bool) {
        if self.antialias != antialias {
            self.antialias = antialias;
            self.sync_default_msaa_slices(true);
        }
    }

    /// The active quality knobs.
    pub fn quality(&self) -> GlQuality {
        self.quality
    }

    /// Largest power-of-two square side allocatable as an RGBA8 plane within half the budget.
    pub(super) fn max_allocatable_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes = (next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(4);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side
    }

    /// Largest power-of-two cube side whose six RGBA8 faces fit half the budget.
    /// WebGL 2 requires `MAX_CUBE_MAP_TEXTURE_SIZE >= 2048`, so the advertised floor matches
    /// the 3D floor; per-upload budgets still cap allocation.
    pub(super) fn max_cube_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes = (next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(4)
                .saturating_mul(6);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side.max(2048.min(MAX_TEXTURE_DIM))
    }

    /// Largest power-of-two 3D side whose RGBA8 volume fits half the budget.
    /// WebGL 2 requires `MAX_3D_TEXTURE_SIZE >= 256`, and conformance uploads 257-wide 3D
    /// levels, so the advertised floor is 512; per-upload budgets still cap allocation.
    pub(super) fn max_allocatable_3d_side(&self) -> u32 {
        let budget = self.max_memory_bytes / 2;
        let mut side = 1u32;
        while side < MAX_TEXTURE_DIM {
            let next = side * 2;
            let bytes = (next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(next as usize)
                .saturating_mul(4);
            if bytes > budget {
                break;
            }
            side = next;
        }
        side.max(512.min(MAX_TEXTURE_DIM))
    }

    /// True when the default drawing buffer uses multisampled antialiasing.
    pub fn antialias_active(&self) -> bool {
        self.default_msaa_active()
    }

    /// The stored context attributes, so the shim never keeps a second copy.
    pub fn get_context_attributes(&self) -> ContextConfig {
        ContextConfig {
            width: self.logical_width,
            height: self.logical_height,
            api: self.api,
            depth: self.default_target.depth.is_some(),
            stencil: self.default_target.stencil.is_some(),
            alpha: self.alpha,
            premultiplied_alpha: self.premultiplied_alpha,
            preserve_drawing_buffer: self.preserve_drawing_buffer,
            max_memory_bytes: self.max_memory_bytes,
        }
    }

    /// Answers `glGetParameter` from the same limits and state enforcement uses.
    pub fn get_parameter(&mut self, pname: u32) -> ParameterValue {
        // A lost context reports nothing; the shim returns null without setting an error.
        if self.context_lost {
            return ParameterValue::Unsupported;
        }
        match pname {
            constants::MAX_TEXTURE_SIZE | constants::MAX_RENDERBUFFER_SIZE => {
                ParameterValue::Int(self.max_allocatable_side() as i32)
            }
            constants::MAX_CUBE_MAP_TEXTURE_SIZE => {
                ParameterValue::Int(self.max_cube_side() as i32)
            }
            constants::MAX_VIEWPORT_DIMS => {
                let side = self.max_allocatable_side() as i32;
                ParameterValue::Ints(vec![side, side])
            }
            constants::UNPACK_ALIGNMENT => ParameterValue::Int(self.unpack.alignment as i32),
            constants::PACK_ALIGNMENT => ParameterValue::Int(self.pack_alignment as i32),
            constants::MAX_VERTEX_ATTRIBS => ParameterValue::Int(MAX_VERTEX_ATTRIBS as i32),
            constants::MAX_VERTEX_UNIFORM_VECTORS => {
                ParameterValue::Int(MAX_VERTEX_UNIFORM_VECTORS as i32)
            }
            constants::MAX_FRAGMENT_UNIFORM_VECTORS => {
                ParameterValue::Int(MAX_FRAGMENT_UNIFORM_VECTORS as i32)
            }
            constants::MAX_VARYING_VECTORS => ParameterValue::Int((MAX_VARYING_SLOTS / 4) as i32),
            constants::MAX_TEXTURE_IMAGE_UNITS | constants::MAX_VERTEX_TEXTURE_IMAGE_UNITS => {
                ParameterValue::Int(MAX_SAMPLERS as i32)
            }
            constants::MAX_COMBINED_TEXTURE_IMAGE_UNITS => {
                ParameterValue::Int(MAX_TEXTURE_UNITS as i32)
            }
            constants::MAX_DRAW_BUFFERS | constants::MAX_COLOR_ATTACHMENTS => {
                if self.api == GlApi::WebGl1 && !self.enabled_extensions.webgl_draw_buffers {
                    self.set_error(constants::INVALID_ENUM);
                    return ParameterValue::Unsupported;
                }
                ParameterValue::Int(MAX_MRT_OUTPUTS as i32)
            }
            constants::MAX_UNIFORM_BUFFER_BINDINGS | constants::MAX_COMBINED_UNIFORM_BLOCKS => {
                ParameterValue::Int(MAX_UBO_BINDINGS as i32)
            }
            constants::MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS
            | constants::MAX_TRANSFORM_FEEDBACK_BUFFERS => {
                ParameterValue::Int(MAX_TF_SEPARATE_ATTRIBS as i32)
            }
            constants::MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS => {
                ParameterValue::Int(MAX_TF_INTERLEAVED_COMPONENTS as i32)
            }
            constants::MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS => {
                ParameterValue::Int(MAX_TF_SEPARATE_COMPONENTS as i32)
            }
            constants::TRANSFORM_FEEDBACK_ACTIVE => ParameterValue::Bool(
                self.transform_feedbacks
                    .get(&self.bound_transform_feedback)
                    .is_some_and(|tf| tf.active),
            ),
            constants::TRANSFORM_FEEDBACK_PAUSED => ParameterValue::Bool(
                self.transform_feedbacks
                    .get(&self.bound_transform_feedback)
                    .is_some_and(|tf| tf.active && tf.paused),
            ),
            constants::TRANSFORM_FEEDBACK_BINDING => {
                ParameterValue::Int(self.bound_transform_feedback as i32)
            }
            constants::TRANSFORM_FEEDBACK_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_transform_feedback_buffer as i32)
            }
            constants::UNIFORM_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_uniform_buffer as i32)
            }
            constants::UNIFORM_BUFFER_START => ParameterValue::Int(0),
            constants::UNIFORM_BUFFER_SIZE => ParameterValue::Int(
                self.buffers
                    .get(&self.bound_uniform_buffer)
                    .map_or(0, |b| b.data.len().min(i32::MAX as usize) as i32),
            ),
            constants::COPY_READ_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_copy_read_buffer as i32)
            }
            constants::COPY_WRITE_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_copy_write_buffer as i32)
            }
            constants::PIXEL_PACK_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_pixel_pack_buffer as i32)
            }
            constants::PIXEL_UNPACK_BUFFER_BINDING => {
                ParameterValue::Int(self.bound_pixel_unpack_buffer as i32)
            }
            constants::SAMPLER_BINDING => {
                ParameterValue::Int(self.bound_samplers[self.active_unit_index()] as i32)
            }
            constants::READ_BUFFER => ParameterValue::Int(self.read_buffer_gl() as i32),
            constants::DRAW_BUFFER0..=constants::DRAW_BUFFER15 => {
                let slot = (pname - constants::DRAW_BUFFER0) as usize;
                let value = if self.bound_draw_fbo == 0 {
                    if slot == 0 && self.default_draw_buffer.is_some() {
                        constants::BACK
                    } else {
                        constants::NONE
                    }
                } else {
                    self.framebuffers
                        .get(&self.bound_draw_fbo)
                        .map_or(constants::NONE, |fbo| {
                            match fbo.draw_buffers.get(slot).copied().flatten() {
                                Some(attachment) => {
                                    constants::COLOR_ATTACHMENT0 + attachment as u32
                                }
                                None => constants::NONE,
                            }
                        })
                };
                ParameterValue::Int(value as i32)
            }
            constants::MAX_3D_TEXTURE_SIZE => {
                ParameterValue::Int(self.max_allocatable_3d_side() as i32)
            }
            constants::MAX_ARRAY_TEXTURE_LAYERS => {
                ParameterValue::Int(MAX_ARRAY_TEXTURE_LAYERS as i32)
            }
            constants::MAX_SAMPLES => ParameterValue::Int(MAX_SAMPLES as i32),
            constants::MAX_UNIFORM_BLOCK_SIZE => ParameterValue::Int(MAX_UNIFORM_BLOCK_SIZE),
            constants::MAX_VERTEX_UNIFORM_BLOCKS | constants::MAX_FRAGMENT_UNIFORM_BLOCKS => {
                ParameterValue::Int(MAX_UBO_BINDINGS as i32)
            }
            constants::MAX_COMBINED_VERTEX_UNIFORM_COMPONENTS => {
                let blocks = MAX_UBO_BINDINGS as i32 * MAX_UNIFORM_BLOCK_SIZE / 4;
                ParameterValue::Int(blocks + MAX_VERTEX_UNIFORM_VECTORS as i32 * 4)
            }
            constants::MAX_COMBINED_FRAGMENT_UNIFORM_COMPONENTS => {
                let blocks = MAX_UBO_BINDINGS as i32 * MAX_UNIFORM_BLOCK_SIZE / 4;
                ParameterValue::Int(blocks + MAX_FRAGMENT_UNIFORM_VECTORS as i32 * 4)
            }
            constants::MAX_VERTEX_UNIFORM_COMPONENTS => {
                ParameterValue::Int(MAX_VERTEX_UNIFORM_VECTORS as i32 * 4)
            }
            constants::MAX_FRAGMENT_UNIFORM_COMPONENTS => {
                ParameterValue::Int(MAX_FRAGMENT_UNIFORM_VECTORS as i32 * 4)
            }
            constants::MAX_VARYING_COMPONENTS => ParameterValue::Int(MAX_VARYING_SLOTS as i32),
            constants::MAX_VERTEX_OUTPUT_COMPONENTS => ParameterValue::Int(64),
            constants::MAX_FRAGMENT_INPUT_COMPONENTS => ParameterValue::Int(64),
            constants::MAX_PROGRAM_TEXEL_OFFSET => ParameterValue::Int(7),
            constants::MIN_PROGRAM_TEXEL_OFFSET => ParameterValue::Int(-8),
            constants::MAX_ELEMENT_INDEX => ParameterValue::Int(0x00FF_FFFF),
            constants::MAX_SERVER_WAIT_TIMEOUT | constants::MAX_CLIENT_WAIT_TIMEOUT_WEBGL => {
                ParameterValue::Int(0)
            }
            constants::MAX_ELEMENTS_VERTICES | constants::MAX_ELEMENTS_INDICES => {
                ParameterValue::Int(MAX_ELEMENTS)
            }
            constants::MAX_TEXTURE_LOD_BIAS => ParameterValue::Float(MAX_TEXTURE_LOD_BIAS),
            constants::MAX_TEXTURE_MAX_ANISOTROPY_EXT => {
                if !self.enabled_extensions.ext_texture_filter_anisotropic {
                    self.set_error(constants::INVALID_ENUM);
                    return ParameterValue::Unsupported;
                }
                ParameterValue::Float(MAX_ANISOTROPY)
            }
            constants::UNIFORM_BUFFER_OFFSET_ALIGNMENT => {
                ParameterValue::Int(UNIFORM_BUFFER_OFFSET_ALIGNMENT)
            }
            constants::VIEWPORT => ParameterValue::Ints(self.viewport.to_vec()),
            constants::SCISSOR_BOX => ParameterValue::Ints(self.scissor_box.to_vec()),
            constants::COLOR_CLEAR_VALUE => ParameterValue::Floats(self.clear_color_value.to_vec()),
            constants::BLEND_COLOR => {
                ParameterValue::Floats(self.blend_state.constant_color.to_vec())
            }
            constants::DEPTH_CLEAR_VALUE => ParameterValue::Float(self.clear_depth_value),
            constants::STENCIL_CLEAR_VALUE => ParameterValue::Int(self.clear_stencil_value),
            constants::DEPTH_RANGE => ParameterValue::Floats(self.depth_range.to_vec()),
            constants::BLEND
            | constants::DEPTH_TEST
            | constants::CULL_FACE
            | constants::SCISSOR_TEST
            | constants::STENCIL_TEST
            | constants::DITHER
            | constants::POLYGON_OFFSET_FILL
            | constants::SAMPLE_ALPHA_TO_COVERAGE
            | constants::SAMPLE_COVERAGE => ParameterValue::Bool(self.is_enabled(pname)),
            constants::RASTERIZER_DISCARD if self.api == GlApi::WebGl2 => {
                ParameterValue::Bool(self.is_enabled(pname))
            }
            constants::DEPTH_WRITEMASK => ParameterValue::Bool(self.depth_mask),
            constants::COLOR_WRITEMASK => ParameterValue::BoolArray(self.color_mask.to_vec()),
            constants::BLEND_SRC_RGB => {
                ParameterValue::Int(self.blend_state.src_rgb.to_gl() as i32)
            }
            constants::BLEND_DST_RGB => {
                ParameterValue::Int(self.blend_state.dst_rgb.to_gl() as i32)
            }
            constants::BLEND_SRC_ALPHA => {
                ParameterValue::Int(self.blend_state.src_alpha.to_gl() as i32)
            }
            constants::BLEND_DST_ALPHA => {
                ParameterValue::Int(self.blend_state.dst_alpha.to_gl() as i32)
            }
            constants::BLEND_EQUATION_RGB => {
                ParameterValue::Int(self.blend_state.eq_rgb.to_gl() as i32)
            }
            constants::BLEND_EQUATION_ALPHA => {
                ParameterValue::Int(self.blend_state.eq_alpha.to_gl() as i32)
            }
            constants::CULL_FACE_MODE => ParameterValue::Int(self.cull_mode as i32),
            constants::FRONT_FACE => ParameterValue::Int(self.front_face as i32),
            constants::DEPTH_FUNC => ParameterValue::Int(self.depth_func as i32),
            constants::LINE_WIDTH => ParameterValue::Float(self.line_width),
            constants::POLYGON_OFFSET_FACTOR => ParameterValue::Float(self.polygon_offset_factor),
            constants::POLYGON_OFFSET_UNITS => ParameterValue::Float(self.polygon_offset_units),
            constants::ALIASED_LINE_WIDTH_RANGE => ParameterValue::Floats(vec![1.0, 1.0]),
            constants::ALIASED_POINT_SIZE_RANGE => ParameterValue::Floats(vec![1.0, 1024.0]),
            constants::GENERATE_MIPMAP_HINT => ParameterValue::Int(constants::DONT_CARE as i32),
            constants::FRAGMENT_SHADER_DERIVATIVE_HINT if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(constants::DONT_CARE as i32)
            }
            constants::SAMPLE_COVERAGE_VALUE => ParameterValue::Float(self.sample_coverage_value),
            constants::SAMPLE_COVERAGE_INVERT => ParameterValue::Bool(self.sample_coverage_invert),
            constants::SAMPLE_BUFFERS => {
                ParameterValue::Int(i32::from(self.bound_draw_samples() > 0))
            }
            constants::STENCIL_FUNC => {
                ParameterValue::Int(self.stencil_state.front.func.to_gl() as i32)
            }
            constants::STENCIL_FAIL => {
                ParameterValue::Int(self.stencil_state.front.fail.to_gl() as i32)
            }
            constants::STENCIL_PASS_DEPTH_FAIL => {
                ParameterValue::Int(self.stencil_state.front.zfail.to_gl() as i32)
            }
            constants::STENCIL_PASS_DEPTH_PASS => {
                ParameterValue::Int(self.stencil_state.front.zpass.to_gl() as i32)
            }
            constants::STENCIL_REF => ParameterValue::Int(self.stencil_state.front.ref_val as i32),
            constants::STENCIL_VALUE_MASK => {
                ParameterValue::Int(self.stencil_state.front.read_mask as i32)
            }
            constants::STENCIL_WRITEMASK => {
                ParameterValue::Int(self.stencil_state.front.write_mask as i32)
            }
            constants::STENCIL_BACK_FUNC => {
                ParameterValue::Int(self.stencil_state.back.func.to_gl() as i32)
            }
            constants::STENCIL_BACK_FAIL => {
                ParameterValue::Int(self.stencil_state.back.fail.to_gl() as i32)
            }
            constants::STENCIL_BACK_PASS_DEPTH_FAIL => {
                ParameterValue::Int(self.stencil_state.back.zfail.to_gl() as i32)
            }
            constants::STENCIL_BACK_PASS_DEPTH_PASS => {
                ParameterValue::Int(self.stencil_state.back.zpass.to_gl() as i32)
            }
            constants::STENCIL_BACK_REF => {
                ParameterValue::Int(self.stencil_state.back.ref_val as i32)
            }
            constants::STENCIL_BACK_VALUE_MASK => {
                ParameterValue::Int(self.stencil_state.back.read_mask as i32)
            }
            constants::STENCIL_BACK_WRITEMASK => {
                ParameterValue::Int(self.stencil_state.back.write_mask as i32)
            }
            constants::RED_BITS
            | constants::GREEN_BITS
            | constants::BLUE_BITS
            | constants::ALPHA_BITS
            | constants::DEPTH_BITS
            | constants::STENCIL_BITS => {
                let bits = self.bound_framebuffer_bits();
                let value = match pname {
                    constants::RED_BITS => bits[0],
                    constants::GREEN_BITS => bits[1],
                    constants::BLUE_BITS => bits[2],
                    constants::ALPHA_BITS => bits[3],
                    constants::DEPTH_BITS => bits[4],
                    _ => bits[5],
                };
                ParameterValue::Int(value)
            }
            constants::SUBPIXEL_BITS => ParameterValue::Int(4),
            constants::UNPACK_FLIP_Y_WEBGL => ParameterValue::Bool(self.unpack.flip_y),
            constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL => {
                ParameterValue::Bool(self.unpack.premultiply_alpha)
            }
            constants::UNPACK_COLORSPACE_CONVERSION_WEBGL => {
                ParameterValue::Int(self.unpack_colorspace as i32)
            }
            // `UNPACK_COLORSPACE_CONVERSION_WEBGL` only stores the GL enum.
            constants::COMPRESSED_TEXTURE_FORMATS => {
                ParameterValue::Uints(compressed_texture_formats(&self.enabled_extensions))
            }
            constants::PACK_ROW_LENGTH if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.pack_row_length as i32)
            }
            constants::PACK_SKIP_PIXELS if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.pack_skip_pixels as i32)
            }
            constants::PACK_SKIP_ROWS if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.pack_skip_rows as i32)
            }
            constants::UNPACK_ROW_LENGTH if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.unpack.row_length as i32)
            }
            constants::UNPACK_SKIP_PIXELS if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.unpack.skip_pixels as i32)
            }
            constants::UNPACK_SKIP_ROWS if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.unpack.skip_rows as i32)
            }
            constants::UNPACK_IMAGE_HEIGHT if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.unpack.image_height as i32)
            }
            constants::UNPACK_SKIP_IMAGES if self.api == GlApi::WebGl2 => {
                ParameterValue::Int(self.unpack.skip_images as i32)
            }
            constants::ARRAY_BUFFER_BINDING => ParameterValue::Int(self.bound_array_buffer as i32),
            constants::ELEMENT_ARRAY_BUFFER_BINDING => ParameterValue::Int(
                self.vaos
                    .get(&self.bound_vao)
                    .map_or(0, |v| v.element_buffer) as i32,
            ),
            constants::VERTEX_ARRAY_BINDING => ParameterValue::Int(self.bound_vao as i32),
            constants::RENDERBUFFER_BINDING => ParameterValue::Int(self.bound_renderbuffer as i32),
            constants::ACTIVE_TEXTURE => ParameterValue::Int(self.active_texture as i32),
            constants::TEXTURE_BINDING_2D => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex2D) as i32)
            }
            constants::TEXTURE_BINDING_CUBE_MAP => {
                ParameterValue::Int(self.texture_binding(TextureTarget::CubeMap) as i32)
            }
            constants::TEXTURE_BINDING_2D_ARRAY => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex2DArray) as i32)
            }
            constants::TEXTURE_BINDING_3D => {
                ParameterValue::Int(self.texture_binding(TextureTarget::Tex3D) as i32)
            }
            constants::SAMPLES => ParameterValue::Int(self.bound_draw_samples()),
            constants::IMPLEMENTATION_COLOR_READ_FORMAT
            | constants::IMPLEMENTATION_COLOR_READ_TYPE => {
                match self.implementation_color_read_pair() {
                    Some((format, ty)) => ParameterValue::Int(
                        if pname == constants::IMPLEMENTATION_COLOR_READ_FORMAT {
                            format as i32
                        } else {
                            ty as i32
                        },
                    ),
                    None => ParameterValue::Unsupported,
                }
            }
            constants::CURRENT_PROGRAM => {
                ParameterValue::Int(self.current_program.unwrap_or(0) as i32)
            }
            constants::FRAMEBUFFER_BINDING => ParameterValue::Int(self.bound_draw_fbo as i32),
            constants::READ_FRAMEBUFFER_BINDING => ParameterValue::Int(self.bound_read_fbo as i32),
            constants::VERSION => ParameterValue::String(
                match self.api {
                    GlApi::WebGl1 => "WebGL 1.0 (kitesurf)",
                    GlApi::WebGl2 => "WebGL 2.0 (kitesurf)",
                }
                .to_string(),
            ),
            constants::SHADING_LANGUAGE_VERSION => ParameterValue::String(
                match self.api {
                    GlApi::WebGl1 => "WebGL GLSL ES 1.0 (kitesurf)",
                    GlApi::WebGl2 => "WebGL GLSL ES 3.00 (kitesurf)",
                }
                .to_string(),
            ),
            constants::RENDERER => ParameterValue::String("kitesurf-webgl".to_string()),
            constants::VENDOR => ParameterValue::String("Cloudflare".to_string()),
            _ => {
                // An unknown pname is `INVALID_ENUM` in WebGL, so the shim never invents a value.
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `READ_BUFFER` enum for the bound read framebuffer.
    fn read_buffer_gl(&self) -> u32 {
        if self.bound_read_fbo == 0 {
            return match self.default_read_buffer {
                ReadBuffer::None => constants::NONE,
                ReadBuffer::Default | ReadBuffer::Attachment(_) => constants::BACK,
            };
        }
        let selection = self
            .framebuffers
            .get(&self.bound_read_fbo)
            .map_or(ReadBuffer::Default, |fbo| fbo.read_buffer);
        match selection {
            ReadBuffer::Default => constants::COLOR_ATTACHMENT0,
            ReadBuffer::None => constants::NONE,
            ReadBuffer::Attachment(index) => constants::COLOR_ATTACHMENT0 + index as u32,
        }
    }

    /// `(format, type)` pair `IMPLEMENTATION_COLOR_READ_*` reports for the read framebuffer,
    /// or `None` with `INVALID_OPERATION` when it is incomplete or has no readable color buffer.
    fn implementation_color_read_pair(&mut self) -> Option<(u32, u32)> {
        if self.framebuffer_status_bound(self.bound_read_fbo) != constants::FRAMEBUFFER_COMPLETE {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let id = self.bound_read_fbo;
        let Some(plane) = self.read_plane(id) else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        if id == 0 {
            let ty = if self.default_target_format.is_float() {
                constants::FLOAT
            } else {
                constants::UNSIGNED_BYTE
            };
            return Some((constants::RGBA, ty));
        }
        let attachment = self
            .framebuffers
            .get(&id)
            .and_then(|fbo| fbo.colors.get(plane).copied().flatten());
        let Some(attachment) = attachment else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        let gl_format = self.attachment_gl_internal_format(attachment);
        match format_validation::gl_internal_format_class(gl_format) {
            format_validation::InternalFormatClass::SignedInt => {
                Some((constants::RGBA_INTEGER, constants::INT))
            }
            format_validation::InternalFormatClass::UnsignedInt => {
                Some((constants::RGBA_INTEGER, constants::UNSIGNED_INT))
            }
            format_validation::InternalFormatClass::FloatOrNorm => {
                let is_float_tex = match attachment {
                    Attachment::Texture {
                        id, face, level, ..
                    } => self.attachment_texture_is_float(id, face, level),
                    Attachment::Renderbuffer { .. } => false,
                };
                let float_readable = (format_validation::gl_internal_format_is_float(gl_format)
                    || is_float_tex)
                    && (self.enabled_extensions.ext_color_buffer_float
                        || self.enabled_extensions.ext_color_buffer_half_float
                        || self.enabled_extensions.oes_texture_float
                        || self.enabled_extensions.oes_texture_half_float);
                if float_readable {
                    Some((constants::RGBA, constants::FLOAT))
                } else {
                    Some((constants::RGBA, constants::UNSIGNED_BYTE))
                }
            }
        }
    }

    /// Sample count of the bound draw framebuffer's attachments.
    pub(super) fn bound_draw_samples(&self) -> i32 {
        let id = self.bound_draw_fbo;
        if id == 0 {
            return if self.default_msaa_active() {
                MAX_SAMPLES as i32
            } else {
                0
            };
        }
        self.fbo_attachment_samples(id) as i32
    }

    /// `[R, G, B, A, depth, stencil]` bits of the bound draw framebuffer.
    fn bound_framebuffer_bits(&self) -> [i32; 6] {
        let id = self.bound_draw_fbo;
        if id == 0 {
            return [
                8,
                8,
                8,
                if self.alpha { 8 } else { 0 },
                if self.default_target.depth.is_some() {
                    24
                } else {
                    0
                },
                if self.default_target.stencil.is_some() {
                    8
                } else {
                    0
                },
            ];
        }
        let Some(fbo) = self.framebuffers.get(&id) else {
            return [0; 6];
        };
        let color = fbo
            .colors
            .iter()
            .flatten()
            .next()
            .map(|attachment| {
                format_validation::gl_internal_format_component_bits(
                    self.attachment_gl_internal_format(*attachment),
                )
            })
            .unwrap_or([0; 4]);
        let depth = fbo.depth.map_or(0, |attachment| {
            format_validation::depth_bits_for_internal_format(
                self.attachment_gl_internal_format(attachment),
            )
        });
        let stencil = fbo.stencil.map_or(0, |attachment| {
            format_validation::stencil_bits_for_internal_format(
                self.attachment_gl_internal_format(attachment),
            )
        });
        [
            color[0] as i32,
            color[1] as i32,
            color[2] as i32,
            color[3] as i32,
            depth,
            stencil,
        ]
    }

    /// True after `force_context_loss` until `restore_context`.
    pub fn is_context_lost(&self) -> bool {
        self.context_lost
    }

    /// `glGetTexParameter` for the texture bound to `target_gl` on the active unit.
    pub fn get_tex_parameter(&mut self, target_gl: u32, pname: u32) -> ParameterValue {
        if !Self::is_texture_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.bound_texture_for(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(tex) = self.textures.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        if self.api == GlApi::WebGl1 && is_webgl2_only_texture_pname(pname) {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let state = tex.sampler;
        let immutable_levels = tex.immutable_levels();
        match pname {
            constants::TEXTURE_MIN_FILTER => ParameterValue::Int(min_filter_gl(&state) as i32),
            constants::TEXTURE_MAG_FILTER => {
                ParameterValue::Int(filter_gl(state.mag_filter) as i32)
            }
            constants::TEXTURE_WRAP_S => ParameterValue::Int(wrap_gl(state.wrap_s) as i32),
            constants::TEXTURE_WRAP_T => ParameterValue::Int(wrap_gl(state.wrap_t) as i32),
            constants::TEXTURE_WRAP_R => ParameterValue::Int(wrap_gl(state.wrap_r) as i32),
            constants::TEXTURE_BASE_LEVEL => ParameterValue::Int(state.base_level as i32),
            constants::TEXTURE_MAX_LEVEL => ParameterValue::Int(state.max_level as i32),
            constants::TEXTURE_MIN_LOD => ParameterValue::Float(state.min_lod),
            constants::TEXTURE_MAX_LOD => ParameterValue::Float(state.max_lod),
            constants::TEXTURE_COMPARE_MODE => ParameterValue::Int(state.compare_mode as i32),
            constants::TEXTURE_COMPARE_FUNC => ParameterValue::Int(state.compare_func as i32),
            constants::TEXTURE_IMMUTABLE_FORMAT => ParameterValue::Bool(immutable_levels.is_some()),
            constants::TEXTURE_IMMUTABLE_LEVELS => {
                ParameterValue::Int(immutable_levels.unwrap_or(0) as i32)
            }
            constants::TEXTURE_MAX_ANISOTROPY_EXT => {
                if !self.enabled_extensions.ext_texture_filter_anisotropic {
                    self.set_error(constants::INVALID_ENUM);
                    return ParameterValue::Unsupported;
                }
                ParameterValue::Float(state.max_anisotropy)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetSamplerParameter` for one sampler object.
    pub fn get_sampler_parameter(&mut self, id: u32, pname: u32) -> ParameterValue {
        let Some(state) = self.samplers.get(&id).copied() else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        match pname {
            constants::TEXTURE_WRAP_S => ParameterValue::Int(wrap_gl(state.wrap_s) as i32),
            constants::TEXTURE_WRAP_T => ParameterValue::Int(wrap_gl(state.wrap_t) as i32),
            constants::TEXTURE_WRAP_R => ParameterValue::Int(wrap_gl(state.wrap_r) as i32),
            constants::TEXTURE_MIN_FILTER => ParameterValue::Int(min_filter_gl(&state) as i32),
            constants::TEXTURE_MAG_FILTER => {
                ParameterValue::Int(filter_gl(state.mag_filter) as i32)
            }
            constants::TEXTURE_MIN_LOD => ParameterValue::Float(state.min_lod),
            constants::TEXTURE_MAX_LOD => ParameterValue::Float(state.max_lod),
            constants::TEXTURE_COMPARE_MODE => ParameterValue::Int(state.compare_mode as i32),
            constants::TEXTURE_COMPARE_FUNC => ParameterValue::Int(state.compare_func as i32),
            constants::TEXTURE_MAX_ANISOTROPY_EXT => {
                if !self.enabled_extensions.ext_texture_filter_anisotropic {
                    self.set_error(constants::INVALID_ENUM);
                    return ParameterValue::Unsupported;
                }
                ParameterValue::Float(state.max_anisotropy)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetBufferParameter` for the buffer bound to `target_gl`.
    pub fn get_buffer_parameter(&mut self, target_gl: u32, pname: u32) -> ParameterValue {
        if !Self::is_buffer_target(target_gl) {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.buffer_for_target(target_gl);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        match pname {
            constants::BUFFER_SIZE => {
                ParameterValue::Int(buffer.data.len().min(i32::MAX as usize) as i32)
            }
            // The command buffer carries no usage hint, so every store reports `STATIC_DRAW`.
            constants::BUFFER_USAGE => ParameterValue::Int(constants::STATIC_DRAW as i32),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetRenderbufferParameter` for the bound renderbuffer.
    pub fn get_renderbuffer_parameter(&mut self, target_gl: u32, pname: u32) -> ParameterValue {
        if target_gl != constants::RENDERBUFFER {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        }
        let id = self.bound_renderbuffer;
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        }
        let Some(rb) = self.renderbuffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        let allocated = rb.width > 0 && rb.height > 0;
        let color_bits = if allocated && !rb.is_depth && !rb.is_stencil {
            format_validation::gl_internal_format_component_bits(rb.internal_fmt)
        } else {
            [0; 4]
        };
        let depth_bits = if allocated {
            format_validation::depth_bits_for_internal_format(rb.internal_fmt)
        } else {
            0
        };
        let stencil_bits = if allocated {
            format_validation::stencil_bits_for_internal_format(rb.internal_fmt)
        } else {
            0
        };
        match pname {
            constants::RENDERBUFFER_WIDTH => ParameterValue::Int(rb.width as i32),
            constants::RENDERBUFFER_HEIGHT => ParameterValue::Int(rb.height as i32),
            constants::RENDERBUFFER_INTERNAL_FORMAT => ParameterValue::Int(rb.internal_fmt as i32),
            constants::RENDERBUFFER_SAMPLES => ParameterValue::Int(rb.samples as i32),
            constants::RENDERBUFFER_RED_SIZE => ParameterValue::Int(color_bits[0] as i32),
            constants::RENDERBUFFER_GREEN_SIZE => ParameterValue::Int(color_bits[1] as i32),
            constants::RENDERBUFFER_BLUE_SIZE => ParameterValue::Int(color_bits[2] as i32),
            constants::RENDERBUFFER_ALPHA_SIZE => ParameterValue::Int(color_bits[3] as i32),
            constants::RENDERBUFFER_DEPTH_SIZE => ParameterValue::Int(depth_bits),
            constants::RENDERBUFFER_STENCIL_SIZE => ParameterValue::Int(stencil_bits),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// `glGetFramebufferAttachmentParameter` for the bound read/draw framebuffer.
    pub fn get_framebuffer_attachment_parameter(
        &mut self,
        target_gl: u32,
        attachment: u32,
        pname: u32,
    ) -> ParameterValue {
        let Some(fbo_id) = self.fbo_for_target(target_gl) else {
            self.set_error(constants::INVALID_ENUM);
            return ParameterValue::Unsupported;
        };
        if self.api == GlApi::WebGl1 {
            if pname == constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING
                && !self.enabled_extensions.ext_srgb
            {
                self.set_error(constants::INVALID_ENUM);
                return ParameterValue::Unsupported;
            }
            if pname == constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE
                && !self.enabled_extensions.ext_color_buffer_half_float
                && !self.enabled_extensions.ext_color_buffer_float
                && !self.enabled_extensions.oes_texture_float
                && !self.enabled_extensions.oes_texture_half_float
            {
                self.set_error(constants::INVALID_ENUM);
                return ParameterValue::Unsupported;
            }
        }
        if fbo_id == 0 {
            if self.api != GlApi::WebGl2 {
                self.set_error(constants::INVALID_OPERATION);
                return ParameterValue::Unsupported;
            }
            let bits = [
                8,
                8,
                8,
                if self.alpha { 8 } else { 0 },
                if self.default_target.depth.is_some() {
                    24
                } else {
                    0
                },
                if self.default_target.stencil.is_some() {
                    8
                } else {
                    0
                },
            ];
            let (exists, components, depth, stencil) = match attachment {
                constants::BACK => (
                    bits[0] > 0 || bits[1] > 0 || bits[2] > 0 || bits[3] > 0,
                    [bits[0], bits[1], bits[2], bits[3]],
                    0,
                    0,
                ),
                constants::DEPTH => (
                    self.default_target.depth.is_some(),
                    [0, 0, 0, 0],
                    bits[4],
                    0,
                ),
                constants::STENCIL => (
                    self.default_target.stencil.is_some(),
                    [0, 0, 0, 0],
                    0,
                    bits[5],
                ),
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    return ParameterValue::Unsupported;
                }
            };
            if !exists {
                return match pname {
                    constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                        ParameterValue::Int(constants::NONE as i32)
                    }
                    _ => {
                        self.set_error(constants::INVALID_OPERATION);
                        ParameterValue::Unsupported
                    }
                };
            }
            return match pname {
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                    ParameterValue::Int(FRAMEBUFFER_DEFAULT as i32)
                }
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => {
                    // A default attachment has no object name.
                    self.set_error(constants::INVALID_ENUM);
                    ParameterValue::Unsupported
                }
                constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => {
                    ParameterValue::Int(constants::LINEAR as i32)
                }
                constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => {
                    ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
                }
                constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE
                | constants::FRAMEBUFFER_ATTACHMENT_GREEN_SIZE
                | constants::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE
                | constants::FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE
                | constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE
                | constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => {
                    self.framebuffer_size_parameter(pname, components, depth, stencil)
                }
                _ => {
                    self.set_error(constants::INVALID_ENUM);
                    ParameterValue::Unsupported
                }
            };
        }
        let Some(fbo) = self.framebuffers.get(&fbo_id) else {
            self.set_error(constants::INVALID_OPERATION);
            return ParameterValue::Unsupported;
        };
        let combined_depth_stencil = attachment == constants::DEPTH_STENCIL_ATTACHMENT;
        if combined_depth_stencil {
            match (fbo.depth, fbo.stencil) {
                (None, None) => {}
                (Some(depth), Some(stencil)) if Self::same_attachment_object(depth, stencil) => {}
                _ => {
                    // WebGL 2 aliases DEPTH_STENCIL_ATTACHMENT to both points; they must
                    // name the same attached object or the query is INVALID_OPERATION.
                    self.set_error(constants::INVALID_OPERATION);
                    return if pname == constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME {
                        ParameterValue::Int(0)
                    } else {
                        ParameterValue::Unsupported
                    };
                }
            }
        }
        let slot = match attachment {
            constants::COLOR_ATTACHMENT0..=constants::COLOR_ATTACHMENT3 => {
                fbo.colors[(attachment - constants::COLOR_ATTACHMENT0) as usize]
            }
            constants::DEPTH_ATTACHMENT => fbo.depth,
            constants::STENCIL_ATTACHMENT => fbo.stencil,
            constants::DEPTH_STENCIL_ATTACHMENT => match (fbo.depth, fbo.stencil) {
                (Some(depth), Some(stencil)) if Self::same_attachment_object(depth, stencil) => {
                    Some(depth)
                }
                _ => None,
            },
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return ParameterValue::Unsupported;
            }
        };
        let Some(slot) = slot else {
            // An unattached point reports NONE; WebGL 2 also answers OBJECT_NAME with null.
            if self.api == GlApi::WebGl1 {
                return match pname {
                    constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                        ParameterValue::Int(constants::NONE as i32)
                    }
                    _ => {
                        self.set_error(constants::INVALID_ENUM);
                        ParameterValue::Unsupported
                    }
                };
            }
            return match pname {
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                    ParameterValue::Int(constants::NONE as i32)
                }
                constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => ParameterValue::Int(0),
                _ => {
                    self.set_error(constants::INVALID_OPERATION);
                    ParameterValue::Unsupported
                }
            };
        };
        match pname {
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => ParameterValue::Int(match slot {
                Attachment::Texture { .. } => constants::TEXTURE as i32,
                Attachment::Renderbuffer { .. } => constants::RENDERBUFFER as i32,
            }),
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => ParameterValue::Int(match slot {
                Attachment::Texture { id, .. } | Attachment::Renderbuffer { id } => id as i32,
            }),
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL => match slot {
                Attachment::Texture { level, .. } => ParameterValue::Int(level),
                Attachment::Renderbuffer { .. } => {
                    // The pname is not valid for a renderbuffer object type.
                    self.set_error(constants::INVALID_ENUM);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE => match slot {
                Attachment::Texture { id, face, .. } => {
                    let is_cube = self
                        .textures
                        .get(&id)
                        .is_some_and(|t| t.target == TextureTarget::CubeMap);
                    if is_cube {
                        ParameterValue::Int(
                            (constants::TEXTURE_CUBE_MAP_POSITIVE_X + face as u32) as i32,
                        )
                    } else {
                        ParameterValue::Int(constants::NONE as i32)
                    }
                }
                Attachment::Renderbuffer { .. } => {
                    self.set_error(constants::INVALID_ENUM);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER => match slot {
                Attachment::Texture { layer, .. } => ParameterValue::Int(layer as i32),
                Attachment::Renderbuffer { .. } => {
                    self.set_error(constants::INVALID_ENUM);
                    ParameterValue::Unsupported
                }
            },
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => {
                let srgb = match slot {
                    Attachment::Texture {
                        id, level, face, ..
                    } => self
                        .textures
                        .get(&id)
                        .and_then(|t| t.level_format(face, level.max(0) as usize))
                        .is_some_and(TexFormat::is_srgb),
                    Attachment::Renderbuffer { id } => {
                        self.renderbuffers.get(&id).is_some_and(|r| {
                            r.internal_fmt == constants::SRGB8_ALPHA8
                                || r.internal_fmt == constants::SRGB8
                        })
                    }
                };
                ParameterValue::Int(if srgb {
                    constants::SRGB
                } else {
                    constants::LINEAR
                } as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => {
                if combined_depth_stencil {
                    // A combined depth-stencil attachment has no single component type.
                    self.set_error(constants::INVALID_OPERATION);
                    return ParameterValue::Unsupported;
                }
                let gl_ifmt = self.attachment_gl_internal_format(slot);
                let is_float_tex = match slot {
                    Attachment::Texture {
                        id, face, level, ..
                    } => self.attachment_texture_is_float(id, face, level),
                    Attachment::Renderbuffer { .. } => false,
                };
                let unsized_format = matches!(
                    gl_ifmt,
                    constants::ALPHA
                        | constants::LUMINANCE
                        | constants::LUMINANCE_ALPHA
                        | constants::RGB
                        | constants::RGBA
                );
                let ty = if unsized_format && is_float_tex {
                    constants::FLOAT
                } else {
                    format_validation::gl_internal_format_component_type(gl_ifmt)
                        .unwrap_or(constants::NONE)
                };
                ParameterValue::Int(ty as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE
            | constants::FRAMEBUFFER_ATTACHMENT_GREEN_SIZE
            | constants::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE
            | constants::FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE
            | constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE
            | constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => {
                let gl_ifmt = self.attachment_gl_internal_format(slot);
                let bits = format_validation::gl_internal_format_component_bits(gl_ifmt);
                let components = [
                    bits[0] as i32,
                    bits[1] as i32,
                    bits[2] as i32,
                    bits[3] as i32,
                ];
                let depth = format_validation::depth_bits_for_internal_format(gl_ifmt);
                let stencil = format_validation::stencil_bits_for_internal_format(gl_ifmt);
                self.framebuffer_size_parameter(pname, components, depth, stencil)
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// True when two attachments name the same WebGL object (texture id or renderbuffer id).
    fn same_attachment_object(a: Attachment, b: Attachment) -> bool {
        match (a, b) {
            (Attachment::Texture { id: x, .. }, Attachment::Texture { id: y, .. }) => x == y,
            (Attachment::Renderbuffer { id: x }, Attachment::Renderbuffer { id: y }) => x == y,
            _ => false,
        }
    }

    /// Answers one framebuffer component-size pname from bits `[R, G, B, A], depth, stencil`.
    fn framebuffer_size_parameter(
        &mut self,
        pname: u32,
        components: [i32; 4],
        depth: i32,
        stencil: i32,
    ) -> ParameterValue {
        match pname {
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE => {
                ParameterValue::Int(constants::NONE as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME => ParameterValue::Int(0),
            constants::FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING => {
                ParameterValue::Int(constants::LINEAR as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE => {
                ParameterValue::Int(constants::UNSIGNED_NORMALIZED as i32)
            }
            constants::FRAMEBUFFER_ATTACHMENT_RED_SIZE => ParameterValue::Int(components[0]),
            constants::FRAMEBUFFER_ATTACHMENT_GREEN_SIZE => ParameterValue::Int(components[1]),
            constants::FRAMEBUFFER_ATTACHMENT_BLUE_SIZE => ParameterValue::Int(components[2]),
            constants::FRAMEBUFFER_ATTACHMENT_ALPHA_SIZE => ParameterValue::Int(components[3]),
            constants::FRAMEBUFFER_ATTACHMENT_DEPTH_SIZE => ParameterValue::Int(depth),
            constants::FRAMEBUFFER_ATTACHMENT_STENCIL_SIZE => ParameterValue::Int(stencil),
            constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LEVEL
            | constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_CUBE_MAP_FACE
            | constants::FRAMEBUFFER_ATTACHMENT_TEXTURE_LAYER => {
                self.set_error(constants::INVALID_OPERATION);
                ParameterValue::Unsupported
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }

    /// Simulates `WEBGL_lose_context.loseContext()`; draws and mutators become no-ops.
    pub fn force_context_loss(&mut self) {
        self.context_lost = true;
        self.error = constants::CONTEXT_LOST_WEBGL;
        self.dirty = true;
    }

    /// Simulates `WEBGL_lose_context.restoreContext()`: the flag clears and polling resumes.
    pub fn restore_context(&mut self) {
        self.context_lost = false;
        self.error = constants::NO_ERROR;
        self.enabled_extensions = EnabledExtensions::default();
        self.dirty = true;
    }

    /// True while the context is lost, so an entry point can short-circuit before mutating.
    pub(super) fn lost(&self) -> bool {
        self.context_lost
    }

    /// The extensions this renderer implements, per API version, as `getSupportedExtensions`.
    pub fn get_supported_extensions(&self) -> &'static [&'static str] {
        match self.api {
            GlApi::WebGl1 => WEBGL1_EXTENSIONS,
            GlApi::WebGl2 => WEBGL2_EXTENSIONS,
        }
    }

    /// Records that the page enabled a supported extension, matching ASCII case-insensitively.
    pub fn enable_extension(&mut self, name: &str) {
        let exts = &mut self.enabled_extensions;
        if name.eq_ignore_ascii_case("EXT_color_buffer_float") {
            exts.ext_color_buffer_float = true;
        } else if name.eq_ignore_ascii_case("EXT_color_buffer_half_float") {
            exts.ext_color_buffer_half_float = true;
        } else if name.eq_ignore_ascii_case("OES_texture_float") {
            exts.oes_texture_float = true;
        } else if name.eq_ignore_ascii_case("OES_texture_float_linear") {
            exts.oes_texture_float_linear = true;
        } else if name.eq_ignore_ascii_case("OES_texture_half_float") {
            exts.oes_texture_half_float = true;
        } else if name.eq_ignore_ascii_case("OES_texture_half_float_linear") {
            exts.oes_texture_half_float_linear = true;
        } else if name.eq_ignore_ascii_case("WEBGL_depth_texture") {
            exts.webgl_depth_texture = true;
        } else if name.eq_ignore_ascii_case("EXT_sRGB") {
            exts.ext_srgb = true;
        } else if name.eq_ignore_ascii_case("EXT_texture_filter_anisotropic") {
            exts.ext_texture_filter_anisotropic = true;
        } else if name.eq_ignore_ascii_case("WEBGL_color_buffer_float") {
            exts.ext_color_buffer_float = true;
        } else if name.eq_ignore_ascii_case("OES_standard_derivatives") {
            exts.oes_standard_derivatives = true;
        } else if name.eq_ignore_ascii_case("EXT_frag_depth") {
            exts.ext_frag_depth = true;
        } else if name.eq_ignore_ascii_case("EXT_shader_texture_lod") {
            exts.ext_shader_texture_lod = true;
        } else if name.eq_ignore_ascii_case("WEBGL_draw_buffers") {
            exts.webgl_draw_buffers = true;
        } else if name.eq_ignore_ascii_case("EXT_blend_minmax") {
            exts.ext_blend_minmax = true;
        } else if name.eq_ignore_ascii_case("OES_vertex_array_object") {
            exts.oes_vertex_array_object = true;
        } else if name.eq_ignore_ascii_case("ANGLE_instanced_arrays") {
            exts.angle_instanced_arrays = true;
        } else if name.eq_ignore_ascii_case("OES_element_index_uint") {
            exts.oes_element_index_uint = true;
        } else if name.eq_ignore_ascii_case("EXT_float_blend") {
            exts.ext_float_blend = true;
        } else if name.eq_ignore_ascii_case("KHR_parallel_shader_compile") {
            exts.khr_parallel_shader_compile = true;
        } else if name.eq_ignore_ascii_case("EXT_depth_clamp") {
            exts.ext_depth_clamp = true;
        } else if name.eq_ignore_ascii_case("WEBGL_multi_draw") {
            exts.webgl_multi_draw = true;
        } else if name.eq_ignore_ascii_case("EXT_render_snorm") {
            exts.ext_render_snorm = true;
        } else if name.eq_ignore_ascii_case("WEBGL_render_shared_exponent") {
            exts.webgl_render_shared_exponent = true;
        } else if name.eq_ignore_ascii_case("WEBGL_compressed_texture_s3tc") {
            exts.webgl_compressed_texture_s3tc = true;
        } else if name.eq_ignore_ascii_case("WEBGL_compressed_texture_s3tc_srgb") {
            exts.webgl_compressed_texture_s3tc_srgb = true;
        } else if name.eq_ignore_ascii_case("EXT_texture_compression_rgtc") {
            exts.ext_texture_compression_rgtc = true;
        }
    }

    /// Answers `getShaderPrecisionFormat` from the fixed ES 3.00 precision table.
    pub fn get_shader_precision_format(
        &mut self,
        shader_type: u32,
        precision_type: u32,
    ) -> Option<(i32, i32, i32)> {
        if !matches!(
            shader_type,
            constants::VERTEX_SHADER | constants::FRAGMENT_SHADER
        ) {
            self.set_error(constants::INVALID_ENUM);
            return None;
        }
        match precision_type {
            constants::LOW_FLOAT | constants::MEDIUM_FLOAT | constants::HIGH_FLOAT => {
                Some((127, 127, 23))
            }
            constants::LOW_INT | constants::MEDIUM_INT | constants::HIGH_INT => Some((31, 30, 0)),
            _ => {
                self.set_error(constants::INVALID_ENUM);
                None
            }
        }
    }

    pub fn memory_used_bytes(&self) -> usize {
        self.memory_bytes
    }

    /// Replaces `old` retained bytes with `new` in the O(1) counter.
    pub(super) fn adjust_memory(&mut self, old: usize, new: usize) {
        replace_counter_bytes(&mut self.memory_bytes, old, new);
    }

    /// Charges one registry entry, refusing it with `OUT_OF_MEMORY` when it would pass the cap.
    pub(super) fn reserve_entry(&mut self, bytes: usize) -> bool {
        if self.memory_bytes.saturating_add(bytes) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        self.memory_bytes = self.memory_bytes.saturating_add(bytes);
        true
    }

    /// Clears the default framebuffer after compositing unless `preserveDrawingBuffer` is set.
    pub fn end_frame(&mut self) {
        if self.preserve_drawing_buffer {
            return;
        }
        let color = if self.alpha {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        self.default_target.clear_color(color, [true; 4], None);
        self.default_target.clear_depth(1.0, true, None);
        self.default_target.clear_stencil(0, 0xFF, None);
        self.sync_default_msaa_slices(true);
        // The buffer is now blank, so a tick that draws nothing composites nothing.
        self.dirty = false;
    }

    /// Total live GL objects across every registry, for the `MAX_LIVE_OBJECTS` cap.
    pub(super) fn live_object_count(&self) -> usize {
        self.buffers.len()
            + self.textures.len()
            + self.samplers.len()
            + self.renderbuffers.len()
            + self.framebuffers.len()
            + self.vaos.len()
            + self.shaders.len()
            + self.programs.len()
            + self.transform_feedbacks.len()
    }

    /// Rejects a new object when the context already holds `MAX_LIVE_OBJECTS`.
    pub(super) fn object_limit_reached(&mut self) -> bool {
        if self.live_object_count() >= MAX_LIVE_OBJECTS {
            self.set_error(constants::OUT_OF_MEMORY);
            return true;
        }
        false
    }

    pub fn get_error(&mut self) -> u32 {
        // A lost context reports CONTEXT_LOST_WEBGL until it is restored.
        if self.context_lost {
            return constants::CONTEXT_LOST_WEBGL;
        }
        let code = self.error;
        self.error = constants::NO_ERROR;
        code
    }

    #[inline(never)]
    pub fn take_dirty(&mut self) -> bool {
        // The frame's writes have been consumed, so the next frame starts with a clean rect.
        self.default_target.clear_frame_dirty_tiles();
        core::mem::take(&mut self.dirty)
    }

    /// Top-down `[x, y, w, h]` enclosing every 32x32 tile the frame wrote, clamped to the
    /// drawing buffer, or `None` when no tile was touched. Read it before `take_dirty`.
    pub fn frame_dirty_rect(&self) -> Option<[u32; 4]> {
        self.default_target.frame_dirty_rect()
    }
}
