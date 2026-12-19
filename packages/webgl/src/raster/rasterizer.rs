// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl Default for ClipScratch {
    fn default() -> Self {
        Self {
            poly: [[0.0; MAX_VERTEX_FLOATS]; MAX_CLIP_VERTS],
            scratch: [[0.0; MAX_VERTEX_FLOATS]; MAX_CLIP_VERTS],
            proj: [[0.0; 4]; MAX_CLIP_VERTS],
            va: [0.0; MAX_VARYING_SLOTS],
            vb: [0.0; MAX_VARYING_SLOTS],
            vc: [0.0; MAX_VARYING_SLOTS],
        }
    }
}

impl Default for Rasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Rasterizer {
    #[inline(never)]
    pub fn new() -> Self {
        Self {
            tris: Vec::new(),
            vary: Vec::new(),
            bin_counts: Vec::new(),
            bin_offsets: Vec::new(),
            bin_cursor: Vec::new(),
            bin_tris: Vec::new(),
            tri_tiles: Vec::new(),
            sort_a: Vec::new(),
            sort_b: Vec::new(),
            sort_active: false,
            radix_counts: Box::new([0u32; 256]),
            clip_scratch: Box::default(),
            proj_verts: Vec::new(),
            cache: TileCache {
                color: [[0; 4]; TILE_PIXELS],
                // Every read of the depth or Hi-Z planes follows a tile load that fills
                // them, so zero-init avoids the 4 KB `1.0` pattern temp on the shadow stack.
                depth: [0.0; TILE_PIXELS],
                stencil: [0; TILE_PIXELS],
                dirty_color: 0,
                dirty_depth: 0,
                dirty_stencil: 0,
                loaded_color: 0,
                hiz_max: [0.0; 16],
                hiz_valid: false,
                hiz_full: false,
                depth_clean: false,
                #[cfg(test)]
                corrupt_hiz: false,
                #[cfg(test)]
                hiz_skips: 0,
            },
            batch: Box::new(Batch {
                qx: [0; QUADS_PER_BATCH],
                qy: [0; QUADS_PER_BATCH],
                depth: [Lane4::zero(); QUADS_PER_BATCH],
                inv_w: [Lane4::zero(); QUADS_PER_BATCH],
                frag_x: [Lane4::zero(); QUADS_PER_BATCH],
                frag_y: [Lane4::zero(); QUADS_PER_BATCH],
                pc_x: [Lane4::zero(); QUADS_PER_BATCH],
                pc_y: [Lane4::zero(); QUADS_PER_BATCH],
                cov: 0,
                early_ok: 0,
                front: true,
                quads: 0,
                multi_tri: false,
                quad_keys: [0; QUADS_PER_BATCH],
                vrs_quads: 0,
                vrs_rows: 0,
                rows: 0,
                vrs_pos: [0; VRS_QUADS],
                vrs_mask: [0; VRS_QUADS],
                vrs_depth: [Lane4::zero(); VRS_QUADS],
                vrs_c1: [0.0; 4],
                vrs_c2: [0.0; 4],
                vrs_stage_c1: [0.0; 4],
                vrs_stage_c2: [0.0; 4],
                vrs_stage_start: 0,
                vrs_stage_len: 0,
                vrs_du_dx: Lane16::zero(),
                vrs_du_dy: Lane16::zero(),
                vrs_dv_dx: Lane16::zero(),
                vrs_dv_dy: Lane16::zero(),
                fs_in: Vec::new(),
                outs: [[Lane16::zero(); 4]; MAX_OUTS],
                tape_regs: [Lane16::zero(); 32],
                builtins: Box::new(FragmentBuiltins {
                    frag_coord_x: Lane16::zero(),
                    frag_coord_y: Lane16::zero(),
                    frag_coord_z: Lane16::zero(),
                    frag_coord_w: Lane16::zero(),
                    front_facing: Lane16::zero(),
                    point_coord_x: Lane16::zero(),
                    point_coord_y: Lane16::zero(),
                }),
                zero_builtins: Box::new(FragmentBuiltins {
                    frag_coord_x: Lane16::zero(),
                    frag_coord_y: Lane16::zero(),
                    frag_coord_z: Lane16::zero(),
                    frag_coord_w: Lane16::zero(),
                    front_facing: Lane16::zero(),
                    point_coord_x: Lane16::zero(),
                    point_coord_y: Lane16::zero(),
                }),
                line_a: [0.0; MAX_VERTEX_FLOATS],
                line_b: [0.0; MAX_VERTEX_FLOATS],
                line_vary: [0.0; MAX_VARYING_SLOTS],
                affine_row: [Lane4::zero(); MAX_VARYING_SLOTS],
                affine_base: [0.0; MAX_VARYING_SLOTS],
                affine_dx: [0.0; MAX_VARYING_SLOTS],
                affine_dy: [0.0; MAX_VARYING_SLOTS],
                affine_col_w2: [Lane4::zero(); AFFINE_COLS],
                affine_col_pw2: [Lane4::zero(); AFFINE_COLS],
                line_last: [(0, 0); 16],
                #[cfg(test)]
                last_line_batched: false,
            }),
            native_kernel: None,
            hiz: HizState {
                written: [0; 16],
                written_z: [0.0; 16],
                tri_blocks: 0,
                tainted: false,
            },
            vrs_consts: VrsConsts {
                ea: [Lane4::zero(); 3],
                eb: [Lane4::zero(); 3],
                ec: [Lane4::zero(); 3],
                eth: [Lane4::zero(); 3],
                zc: [Lane4::zero(); 3],
                inv_area: Lane4::zero(),
            },
            tile: Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            },
            max_scratch_bytes: usize::MAX,
            last_draw_oom: false,
            line_batching: true,
            max_point_line_quads: MAX_POINT_LINE_QUADS_PER_DRAW,
            vrs_2x2: false,
            #[cfg(test)]
            store_rows_written: 0,
            #[cfg(test)]
            color_rows_loaded: 0,
            #[cfg(test)]
            solid_path_tiles: 0,
            #[cfg(test)]
            discard_full_quads: 0,
            #[cfg(test)]
            raster_passes: 0,
            #[cfg(test)]
            force_untiled: false,
            #[cfg(test)]
            force_vm: false,
            #[cfg(test)]
            force_scalar_frag_depth: false,
            #[cfg(test)]
            front_to_back_sort: true,
            #[cfg(test)]
            vrs_quads_pushed: 0,
            #[cfg(test)]
            vrs_sub_quads: 0,
            #[cfg(test)]
            hiz_tiles_skipped: 0,
            #[cfg(test)]
            persistent_hiz: true,
            #[cfg(test)]
            force_vrs_generic: false,
            #[cfg(test)]
            direct_affine_quads: 0,
            #[cfg(test)]
            native_evals: 0,
            #[cfg(test)]
            f32_fast_flushes: 0,
            #[cfg(test)]
            rgba8_target_flushes: 0,
            #[cfg(test)]
            read_only_zless_quads: 0,
        }
    }
}

/// Runtime-indexed binner emit dispatch, keeping `emit_mode` and the indexed emit out
/// of `draw_primitives_with`; wasm-opt single-caller inlining ignores `#[inline(never)]`.
type BinnerEmitFn = for<'a, 'b, 'c, 'd, 'e, 'f> fn(
    &'a mut Binner<'b>,
    PrimitiveMode,
    &'c [f32],
    usize,
    Option<IndexedTriangles<'d>>,
    &'e mut ClipScratch,
    &'f mut Vec<ProjectedVert>,
);

fn emit_mode_entry(
    binner: &mut Binner<'_>,
    mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    _indexed: Option<IndexedTriangles<'_>>,
    scratch: &mut ClipScratch,
    _proj_verts: &mut Vec<ProjectedVert>,
) {
    binner.emit_mode(mode, vertices, stride, scratch);
}

fn emit_indexed_entry(
    binner: &mut Binner<'_>,
    _mode: PrimitiveMode,
    vertices: &[f32],
    stride: usize,
    indexed: Option<IndexedTriangles<'_>>,
    scratch: &mut ClipScratch,
    proj_verts: &mut Vec<ProjectedVert>,
) {
    if let Some(idx) = indexed {
        binner.emit_indexed_triangles(vertices, stride, idx, scratch, proj_verts);
    }
}

/// `0` = non-indexed emits, `1` = indexed triangles.
const BINNER_EMIT: [BinnerEmitFn; 2] = [emit_mode_entry, emit_indexed_entry];

/// Runtime-indexed separable fast path, keeping its large recognizer and executor out
/// of `draw_primitives_with`; wasm-opt single-caller inlining ignores `#[inline(never)]`.
type SeparableTryFn = for<'a, 'b, 'c, 'd, 'e, 'f, 'g> fn(
    &'a Rasterizer,
    usize,
    Option<Option<&'b NativeFragKernel>>,
    &'c [f32],
    &'d DrawState,
    &'e mut RenderTarget,
    &'f dyn TextureSampler,
) -> bool;

/// Attempts the separable blur fast path for a tiny draw; `true` when it painted.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn try_separable_draw_with(
    rasterizer: &Rasterizer,
    vary_stride: usize,
    preset_kernel: Option<Option<&NativeFragKernel>>,
    fs_uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    samplers: &dyn TextureSampler,
    vrs_2x2: bool,
) -> bool {
    let sep_kernel = match preset_kernel {
        Some(kernel) => kernel,
        None => rasterizer.native_kernel.as_ref(),
    };
    let Some(NativeFragKernel::Micro(tape)) = sep_kernel else {
        return false;
    };
    let Some(plan) = fast_kernels::separable::try_extract_separable_draw(tape, fs_uniforms) else {
        return false;
    };
    let Some(quad) = fast_kernels::separable::separable_quad_from_tris(
        &rasterizer.tris,
        &rasterizer.vary,
        vary_stride,
        state,
        target,
        plan.uv_slot,
        vrs_2x2,
    ) else {
        return false;
    };
    fast_kernels::separable::try_run_separable_plan_bound(&plan, state, target, samplers, quad)
}

/// Entry for `vrs_2x2 = false`; the pair keeps the shared body out of the hot draw path.
fn separable_try_native(
    rasterizer: &Rasterizer,
    vary_stride: usize,
    preset_kernel: Option<Option<&NativeFragKernel>>,
    fs_uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    samplers: &dyn TextureSampler,
) -> bool {
    try_separable_draw_with(
        rasterizer,
        vary_stride,
        preset_kernel,
        fs_uniforms,
        state,
        target,
        samplers,
        false,
    )
}

/// Entry for `vrs_2x2 = true`.
fn separable_try_2x2(
    rasterizer: &Rasterizer,
    vary_stride: usize,
    preset_kernel: Option<Option<&NativeFragKernel>>,
    fs_uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    samplers: &dyn TextureSampler,
) -> bool {
    try_separable_draw_with(
        rasterizer,
        vary_stride,
        preset_kernel,
        fs_uniforms,
        state,
        target,
        samplers,
        true,
    )
}

/// `0` = per-pixel lanes (`vrs_2x2` off), `1` = 2x2 variable-rate lanes.
const SEPARABLE_TRY: [SeparableTryFn; 2] = [separable_try_native, separable_try_2x2];

/// Runtime-indexed tables retaining the large draw setup, binning, and raster passes
/// out of `draw_primitives_with`; wasm-opt single-caller inlining ignores
/// `#[inline(never)]`.
type RasterNewFn = for<'a> fn(
    &'a mut DrawCtx<'a>,
    &'a [PreparedTri],
    &'a [f32],
    &'a mut Batch,
    &'a mut RenderTarget,
    Option<&'a mut TileCache>,
    &'a mut ShaderVm,
    Option<&'a NativeFragKernel>,
    &'a mut HizState,
    &'a mut VrsConsts,
    &'a mut Rect,
) -> Raster<'a>;

#[allow(clippy::too_many_arguments)]
fn raster_new_cached<'a>(
    ctx: &'a mut DrawCtx<'a>,
    tris: &'a [PreparedTri],
    vary: &'a [f32],
    batch: &'a mut Batch,
    target: &'a mut RenderTarget,
    cache: Option<&'a mut TileCache>,
    vm: &'a mut ShaderVm,
    native_kernel: Option<&'a NativeFragKernel>,
    hiz: &'a mut HizState,
    consts: &'a mut VrsConsts,
    tile: &'a mut Rect,
) -> Raster<'a> {
    Raster::new(
        ctx,
        tris,
        vary,
        batch,
        target,
        cache,
        vm,
        native_kernel,
        hiz,
        consts,
        tile,
    )
}

#[allow(clippy::too_many_arguments)]
fn raster_new_uncached<'a>(
    ctx: &'a mut DrawCtx<'a>,
    tris: &'a [PreparedTri],
    vary: &'a [f32],
    batch: &'a mut Batch,
    target: &'a mut RenderTarget,
    _cache: Option<&'a mut TileCache>,
    vm: &'a mut ShaderVm,
    native_kernel: Option<&'a NativeFragKernel>,
    hiz: &'a mut HizState,
    consts: &'a mut VrsConsts,
    tile: &'a mut Rect,
) -> Raster<'a> {
    Raster::new(
        ctx,
        tris,
        vary,
        batch,
        target,
        None,
        vm,
        native_kernel,
        hiz,
        consts,
        tile,
    )
}

/// `0` = target tile cache unused, `1` = tiled draw.
const RASTER_NEW: [RasterNewFn; 2] = [raster_new_uncached, raster_new_cached];

/// `0` = empty bin list, `1` = scattered tile bins.
type RasterRunFn = for<'a, 'b, 'c, 'd> fn(&'a mut Raster<'b>, &'c [u32], &'d [u32], i32);

fn raster_run_empty<'a, 'b, 'c, 'd>(
    raster: &'a mut Raster<'b>,
    _bin_tris: &'c [u32],
    _bin_offsets: &'d [u32],
    _tiles_x: i32,
) {
    raster.run(&[], &[], 0);
}

fn raster_run_entry<'a, 'b, 'c, 'd>(
    raster: &'a mut Raster<'b>,
    bin_tris: &'c [u32],
    bin_offsets: &'d [u32],
    tiles_x: i32,
) {
    raster.run(bin_tris, bin_offsets, tiles_x);
}

const RASTER_RUN: [RasterRunFn; 2] = [raster_run_empty, raster_run_entry];

/// `0` = fewer than eight triangles (no sort), `1` = sort then build bins.
type RasterBinsFn = fn(&mut Rasterizer, &DrawState, &CompiledProgram, usize, i32);

fn prepare_bins_small(
    rasterizer: &mut Rasterizer,
    _state: &DrawState,
    _program: &CompiledProgram,
    tile_count: usize,
    tiles_x: i32,
) {
    rasterizer.build_bins(tile_count, tiles_x);
}

fn prepare_bins_sorted(
    rasterizer: &mut Rasterizer,
    state: &DrawState,
    program: &CompiledProgram,
    tile_count: usize,
    tiles_x: i32,
) {
    rasterizer.sort_front_to_back(state, program);
    rasterizer.build_bins(tile_count, tiles_x);
}

const RASTER_BINS: [RasterBinsFn; 2] = [prepare_bins_small, prepare_bins_sorted];

impl Rasterizer {
    /// Caps the scratch one draw may allocate. Defaults to unlimited.
    pub fn set_max_scratch_bytes(&mut self, max_bytes: usize) {
        self.max_scratch_bytes = max_bytes;
    }

    /// Enables 2x2 variable-rate shading: one shaded centre sample per quad, broadcast to
    /// the quad's covered pixels, while coverage and early-Z stay at native resolution.
    pub fn set_vrs_2x2(&mut self, enabled: bool) {
        self.vrs_2x2 = enabled;
    }

    /// True when the last `draw_primitives` call was rejected for exceeding the cap.
    pub fn last_draw_oom(&self) -> bool {
        self.last_draw_oom
    }

    /// Test hook: disables the batched line path so a differential test can compare it.
    #[cfg(test)]
    pub(super) fn set_line_batching(&mut self, enabled: bool) {
        self.line_batching = enabled;
    }

    /// Test hook: shrinks the per-draw point/line work cap so truncation is cheap to reach.
    #[cfg(test)]
    pub(super) fn set_max_point_line_quads(&mut self, max: usize) {
        self.max_point_line_quads = max;
    }

    /// Test hook: bypasses the tile cache so a differential test has a per-pixel reference.
    #[cfg(test)]
    pub(super) fn set_force_untiled(&mut self, enabled: bool) {
        self.force_untiled = enabled;
    }

    /// Test hook: disables the native fragment kernels so a test can run the VM.
    #[cfg(test)]
    pub(super) fn set_force_vm(&mut self, enabled: bool) {
        self.force_vm = enabled;
    }

    /// Test hook: disables the SIMD `gl_FragDepth` flush so a differential test can compare.
    #[cfg(test)]
    pub(super) fn set_force_scalar_frag_depth(&mut self, enabled: bool) {
        self.force_scalar_frag_depth = enabled;
    }

    /// Test hook: turns the front-to-back `LESS` reorder off for a differential reference.
    #[cfg(test)]
    pub(super) fn set_front_to_back_sort(&mut self, enabled: bool) {
        self.front_to_back_sort = enabled;
    }

    /// Test hook: keeps (or drops) the cross-draw 8x8 bound, so a benchmark can compare both.
    #[cfg(test)]
    pub(super) fn set_persistent_hiz(&mut self, enabled: bool) {
        self.persistent_hiz = enabled;
    }

    /// Scratch bytes one prepared triangle adds: its record, tile range, varyings, sort entries.
    pub(super) fn per_tri_scratch_bytes(vary_stride: usize) -> Option<usize> {
        let vary = vary_stride
            .checked_mul(3)?
            .checked_mul(core::mem::size_of::<f32>())?;
        core::mem::size_of::<PreparedTri>()
            .checked_add(core::mem::size_of::<TileRange>())?
            .checked_add(vary)?
            .checked_add(SORT_BYTES_PER_TRI)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_primitives(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[ClipVertex],
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
    ) {
        // Fixed-size form: repack into the compact stride this program's varyings need.
        let slots = (program.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let mut compact = Vec::with_capacity(vertices.len().saturating_mul(stride));
        for vertex in vertices {
            compact.extend_from_slice(&vertex.clip);
            compact.push(vertex.point_size);
            compact.extend_from_slice(&vertex.varyings[..slots]);
        }
        self.draw_primitives_with(
            mode,
            &compact,
            stride,
            program,
            fs_uniforms,
            samplers,
            state,
            target,
            vm,
            None,
            None,
        )
    }

    /// `draw_primitives` with the fragment kernel `link_program` cached on the program, so a
    /// draw never re-runs recognition or allocates its register map.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_primitives_cached(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
        kernel: Option<&NativeFragKernel>,
    ) {
        self.draw_primitives_with(
            mode,
            vertices,
            stride,
            program,
            fs_uniforms,
            samplers,
            state,
            target,
            vm,
            Some(kernel),
            None,
        )
    }

    /// Indexed triangle draw over deduped unique vertices: projects each unique vertex once
    /// and expands the index slots inside the binner.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_indexed_triangles_with(
        &mut self,
        vertices: &[f32],
        stride: usize,
        slots: &[u32],
        unique_len: usize,
        instances: usize,
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
        kernel: Option<&NativeFragKernel>,
    ) {
        self.draw_primitives_with(
            PrimitiveMode::Triangles,
            vertices,
            stride,
            program,
            fs_uniforms,
            samplers,
            state,
            target,
            vm,
            Some(kernel),
            Some(IndexedTriangles {
                slots,
                unique_len,
                instances,
            }),
        );
    }

    /// Recognizes the draw's native kernel into the reusable slot without a stack copy.
    #[inline(never)]
    pub(super) fn recognize_native_kernel(
        &mut self,
        program: &CompiledProgram,
        writes_color: bool,
    ) {
        self.native_kernel = recognize_fast_kernel(program, writes_color, true);
    }

    /// Zeroes the live bin count prefix after an early return before `build_bins` reads it.
    fn clear_bin_counts(&mut self, tile_count: usize) {
        if let Some(counts) = self.bin_counts.get_mut(..tile_count) {
            counts.fill(0);
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn draw_primitives_with(
        &mut self,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
        program: &CompiledProgram,
        fs_uniforms: &[f32],
        samplers: &dyn TextureSampler,
        state: &DrawState,
        target: &mut RenderTarget,
        vm: &mut ShaderVm,
        preset_kernel: Option<Option<&NativeFragKernel>>,
        indexed: Option<IndexedTriangles<'_>>,
    ) {
        self.last_draw_oom = false;
        target.samples_passed = false;
        #[cfg(test)]
        {
            self.store_rows_written = 0;
            self.color_rows_loaded = 0;
            self.solid_path_tiles = 0;
            self.discard_full_quads = 0;
            self.vrs_quads_pushed = 0;
            self.direct_affine_quads = 0;
            self.native_evals = 0;
            self.f32_fast_flushes = 0;
            self.rgba8_target_flushes = 0;
            self.read_only_zless_quads = 0;
            self.raster_passes += 1;
        }
        // `stride` is `5 + vary_stride` for the program, so a shorter buffer stores no vertex.
        if vertices.is_empty()
            || !(CLIP_HEADER_FLOATS..=MAX_VERTEX_FLOATS).contains(&stride)
            || vertices.len() < stride
            || target.width == 0
            || target.height == 0
        {
            return;
        }
        if let Some(idx) = indexed {
            if idx.unique_len == 0 || idx.instances == 0 || idx.slots.is_empty() {
                return;
            }
        }
        let Some(clip) = clip_rect(state, target) else {
            return;
        };
        let vary_stride = program.total_varying_slots as usize;
        if vary_stride > MAX_VARYING_SLOTS {
            return;
        }
        let writes_color = writes_any_color(state, target);
        // A `gl_FragDepth` shader decides depth per pixel, so no path may early-Z or pack
        // bytes for it; the draw falls through to the late-Z general flush instead.
        let frag_depth = program.fs.reflection.writes_frag_depth;
        #[cfg(test)]
        let force_vm = self.force_vm;
        #[cfg(not(test))]
        let force_vm = false;
        let a2c = state.alpha_to_coverage_threshold.is_some();
        let uses_discard = program.fs.reflection.uses_discard || a2c;
        let force_opaque_alpha = state.force_opaque_alpha;
        let has_depth = target.depth.is_some();
        let has_stencil = target.stencil.is_some();
        let cache = CachePlan {
            color: writes_color,
            depth_load: state.depth.test_enabled && has_depth,
            depth_store: state.depth.test_enabled && state.depth.write_mask && has_depth,
            stencil_load: state.stencil.enabled && has_stencil,
            stencil_store: state.stencil.enabled && has_stencil && stencil_ops_write(state),
        };
        let color_outputs = effective_color_outputs(
            program.fs.reflection.color_output_count as usize,
            state,
            target,
        );
        let color_format = target
            .colors
            .first()
            .and_then(Option::as_ref)
            .map(ColorPlane::format);
        let color_is_rgba8 = color_format == Some(ColorFormat::Rgba8);
        let color_is_rgba32f = color_format == Some(ColorFormat::Rgba32F);
        let single_f32 = color_is_rgba32f
            && writes_color
            && color_outputs == 1
            && state.draw_buffers[0] == Some(0);
        let sample_shifted = state.sample_offset != [0.0, 0.0];
        let fast_color = if !force_vm
            && !sample_shifted
            && writes_color
            && !uses_discard
            && !frag_depth
            && state.draw_buffers[1..].iter().all(Option::is_none)
            && !single_f32
        {
            program.fs.reflection.trivial
        } else {
            None
        };
        let needs_depth = state.depth.test_enabled && has_depth;
        let stencil_on = state.stencil.enabled && has_stencil;
        // A `gl_FragDepth` draw cannot test depth before shading, so no early test runs.
        let has_pixel_test = (needs_depth || stencil_on) && !frag_depth;
        // The kernel runs on cached targets and single `Rgba32F` targets; stencil draws keep
        // the VM so their fail/zfail side effects stay on the existing paths.
        if frag_depth || stencil_on || force_vm || a2c {
            self.native_kernel = None;
        }
        let opaque_direct_color = !needs_depth
            && !stencil_on
            && !state.blend.enabled
            && state.color_mask == [true; 4]
            && color_outputs == 1
            && state.draw_buffers[0] == Some(0);
        let mut ctx = DrawCtx {
            program,
            fs_uniforms,
            samplers,
            state,
            clip,
            height: target.height as f32,
            vary_stride,
            flat_mask: program.flat_varying_mask,
            uses_discard,
            fast_color,
            fast_rgba: None,
            fast_packed: None,
            color_outputs,
            writes_color,
            has_depth,
            has_stencil,
            cache,
            builtin_mask: program.fs.reflection.builtin_mask,
            needs_depth,
            has_pixel_test,
            opaque_direct_color,
            color_is_rgba8,
            force_opaque_alpha,
            line_batching: self.line_batching,
            frag_depth,
            vrs_2x2: self.vrs_2x2 && !a2c,
        };
        ctx.fast_rgba = match fast_color {
            Some(TrivialFragment::ConstantColor(bits)) => Some(bits.map(f32::from_bits)),
            Some(TrivialFragment::UniformColor { uniform_offset }) => {
                let off = uniform_offset as usize;
                Some([
                    fs_uniforms.get(off).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 1).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 2).copied().unwrap_or(0.0),
                    fs_uniforms.get(off + 3).copied().unwrap_or(0.0),
                ])
            }
            _ => None,
        };
        ctx.fast_packed = ctx
            .fast_rgba
            .map(|rgba| force_alpha_packed(rgba.map(pack_u8), force_opaque_alpha));
        // The tile cache covers the common single-linear-RGBA8-attachment case, plus
        // depth-only FBOs (no color plane) whose triangles only write depth.
        let depth_only_target = target.colors.iter().all(Option::is_none);
        let triangle_mode = matches!(
            mode,
            PrimitiveMode::Triangles | PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan
        );
        // A `gl_FragDepth` draw may use the tile cache for single-RGBA8 color writes, but
        // `flush` still needs its late-Z branch: discard draws bypass the cache because the
        // cached discard flush tests the interpolated depth instead of the shader output.
        let frag_depth_cache = frag_depth
            && writes_color
            && !uses_discard
            && state.depth.test_enabled
            && state.depth.write_mask
            && color_is_rgba8
            && color_outputs <= 1
            && state.draw_buffers[0] == Some(0);
        let use_cache = frag_depth_cache
            || (!frag_depth
                && ((color_is_rgba8 && color_outputs <= 1 && state.draw_buffers[0] == Some(0))
                    || (depth_only_target
                        && triangle_mode
                        && !writes_color
                        && color_outputs == 0)));
        #[cfg(test)]
        let use_cache = use_cache && !self.force_untiled;
        // Points, lines, and every cache-bypassing draw commit straight to the target,
        // so no tile of either plane is known clean afterwards.
        let tiled = use_cache
            && matches!(
                mode,
                PrimitiveMode::Triangles
                    | PrimitiveMode::TriangleStrip
                    | PrimitiveMode::TriangleFan
            );
        if !tiled {
            target.invalidate_all_clean();
            target.mark_frame_dirty_all();
        }
        self.batch.reset(vary_stride);
        let mut tiles_x = 0i32;
        let mut tile_count = 0usize;
        // One `Raster` binding across all modes keeps the hot-path frame small.
        let mut raster;
        match mode {
            PrimitiveMode::Points
            | PrimitiveMode::Lines
            | PrimitiveMode::LineStrip
            | PrimitiveMode::LineLoop => {
                raster = RASTER_NEW[usize::from(use_cache)](
                    &mut ctx,
                    &[],
                    &[],
                    &mut self.batch,
                    target,
                    None,
                    vm,
                    None,
                    &mut self.hiz,
                    &mut self.vrs_consts,
                    &mut self.tile,
                );
            }
            PrimitiveMode::Triangles
            | PrimitiveMode::TriangleStrip
            | PrimitiveMode::TriangleFan => {
                tiles_x = (clip.w + TILE_SIZE - 1) / TILE_SIZE;
                let tiles_y = (clip.h + TILE_SIZE - 1) / TILE_SIZE;
                tile_count = (tiles_x * tiles_y).max(0) as usize;
                self.tris.clear();
                self.sort_active = false;
                self.vary.clear();
                self.tri_tiles.clear();
                // `bin_counts` stays all zeros between draws; `build_bins` resets it as it
                // reads, and every early return after emitting clears the live prefix.
                if self.bin_counts.len() < tile_count {
                    self.bin_counts.resize(tile_count, 0);
                }
                let proj_bytes = match indexed {
                    Some(idx) => match idx
                        .unique_len
                        .checked_mul(idx.instances)
                        .and_then(|n| n.checked_mul(core::mem::size_of::<ProjectedVert>()))
                    {
                        Some(bytes) => bytes,
                        None => {
                            self.last_draw_oom = true;
                            return;
                        }
                    },
                    None => 0,
                };
                let (max_tris, vary_cap) = if self.max_scratch_bytes == usize::MAX {
                    (usize::MAX, usize::MAX)
                } else {
                    let per_tri = Self::per_tri_scratch_bytes(vary_stride);
                    let bin_counts_bytes = tile_count.saturating_mul(core::mem::size_of::<u32>());
                    let max_tris = match per_tri {
                        Some(per) if per > 0 => {
                            self.max_scratch_bytes
                                .saturating_sub(bin_counts_bytes)
                                .saturating_sub(proj_bytes)
                                / per
                        }
                        _ => 0,
                    };
                    let vary_cap = max_tris
                        .checked_mul(vary_stride)
                        .and_then(|n| n.checked_mul(3))
                        .unwrap_or(usize::MAX);
                    (max_tris, vary_cap)
                };
                let oom = {
                    let clip_scratch = &mut *self.clip_scratch;
                    let proj_verts = &mut self.proj_verts;
                    let ctx_ref: &DrawCtx = &ctx;
                    let mut binner = Binner {
                        ctx: ctx_ref,
                        tris: &mut self.tris,
                        vary: &mut self.vary,
                        bin_counts: &mut self.bin_counts[..tile_count],
                        tri_tiles: &mut self.tri_tiles,
                        tiles_x,
                        max_scratch_bytes: self.max_scratch_bytes,
                        tris_cap: max_tris,
                        vary_cap,
                        proj_bytes,
                        oom: false,
                    };
                    let emit_index = usize::from(indexed.is_some());
                    BINNER_EMIT[emit_index](
                        &mut binner,
                        mode,
                        vertices,
                        stride,
                        indexed,
                        clip_scratch,
                        proj_verts,
                    );
                    binner.oom
                };
                if oom {
                    self.clear_bin_counts(tile_count);
                    self.last_draw_oom = true;
                    return;
                }
                if self.tris.is_empty() {
                    return;
                }
                if !frag_depth && !stencil_on && !force_vm && !a2c && preset_kernel.is_none() {
                    self.recognize_native_kernel(program, writes_color);
                }
                if self.tris.len() <= 2
                    && writes_color
                    && color_outputs == 1
                    && !state.depth.test_enabled
                    && !state.stencil.enabled
                    && !state.blend.enabled
                    && state.color_mask == [true; 4]
                    && state.draw_buffers[0] == Some(0)
                    && !frag_depth
                    && !ctx.uses_discard
                    && !force_vm
                {
                    let sep_index = usize::from(self.vrs_2x2);
                    if SEPARABLE_TRY[sep_index](
                        self,
                        vary_stride,
                        preset_kernel,
                        fs_uniforms,
                        state,
                        target,
                        samplers,
                    ) {
                        #[cfg(test)]
                        {
                            self.native_evals += 1;
                        }
                        self.clear_bin_counts(tile_count);
                        return;
                    }
                }
                RASTER_BINS[usize::from(self.tris.len() >= 8)](
                    self, state, program, tile_count, tiles_x,
                );
                if self.last_draw_oom {
                    return;
                }
                let kernel = if frag_depth || stencil_on || force_vm || a2c {
                    None
                } else {
                    // The link-time kernel assumes color is written, so a masked draw only
                    // needs depth.
                    match preset_kernel {
                        Some(kernel) if writes_color => kernel,
                        Some(kernel) => kernel.map(|_| &NativeFragKernel::DepthOnly),
                        None => self.native_kernel.as_ref(),
                    }
                };
                let cache = if use_cache {
                    Some(&mut self.cache)
                } else {
                    None
                };
                raster = RASTER_NEW[usize::from(use_cache)](
                    &mut ctx,
                    &self.tris,
                    &self.vary,
                    &mut self.batch,
                    target,
                    cache,
                    vm,
                    kernel,
                    &mut self.hiz,
                    &mut self.vrs_consts,
                    &mut self.tile,
                );
            }
        }
        #[cfg(test)]
        {
            raster.persistent_hiz = self.persistent_hiz;
            raster.force_scalar_frag_depth = self.force_scalar_frag_depth;
            raster.force_vrs_generic = self.force_vrs_generic;
        }
        let mut quad_budget = self.max_point_line_quads;
        let truncated = match mode {
            PrimitiveMode::Triangles
            | PrimitiveMode::TriangleStrip
            | PrimitiveMode::TriangleFan => {
                let total = self.bin_offsets[tile_count] as usize;
                RASTER_RUN[usize::from(total != 0)](
                    &mut raster,
                    &self.bin_tris[..total],
                    &self.bin_offsets[..tile_count + 1],
                    tiles_x,
                );
                #[cfg(test)]
                {
                    self.vrs_quads_pushed = raster.vrs_quads_pushed;
                    self.vrs_sub_quads = raster.vrs_sub_quads;
                    self.hiz_tiles_skipped = raster.hiz_tiles_skipped;
                    self.direct_affine_quads = raster.direct_affine_quads;
                    self.native_evals = raster.native_evals;
                    self.f32_fast_flushes = raster.f32_fast_flushes;
                }
                false
            }
            _ => {
                let code = usize::from(!matches!(mode, PrimitiveMode::Points));
                POINT_LINE_DRAW[code](&mut raster, mode, vertices, stride, &mut quad_budget)
            }
        };
        #[cfg(test)]
        {
            self.store_rows_written = raster.store_rows_written;
            self.color_rows_loaded = raster.color_rows_loaded;
            self.solid_path_tiles = raster.solid_path_tiles;
            self.discard_full_quads = raster.discard_full_quads;
            self.rgba8_target_flushes = raster.rgba8_target_flushes;
            self.read_only_zless_quads = raster.read_only_zless_quads;
        }
        if truncated {
            self.last_draw_oom = true;
        }
    }

    /// Sorts opaque `LESS` triangles nearest-first into `sort_a` so tile Hi-Z and early-Z
    /// reject occluded layers before shading. Strict `LESS` makes the winning pixel independent
    /// of order, and the stable sort keeps the original order for equal `z_min`, so coplanar
    /// ties still resolve to the first-drawn triangle exactly as before.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    #[inline(never)]
    pub(super) fn sort_front_to_back(&mut self, state: &DrawState, program: &CompiledProgram) {
        #[cfg(test)]
        if !self.front_to_back_sort {
            self.sort_active = false;
            return;
        }
        if !state.depth.test_enabled
            || state.depth.func != CompareFunc::Less
            || !state.depth.write_mask
            || state.blend.enabled
            || state.stencil.enabled
            || program.fs.reflection.uses_discard
            || state.alpha_to_coverage_threshold.is_some()
            || self.tris.len() < 8
        {
            self.sort_active = false;
            return;
        }
        let n = self.tris.len();
        self.sort_a.clear();
        self.sort_b.clear();
        if self.sort_a.try_reserve_exact(n).is_err() || self.sort_b.try_reserve_exact(n).is_err() {
            self.sort_active = false;
            return;
        }
        let mut first_key = 0u32;
        let mut prev_key = 0u32;
        let mut key_diff = 0u32;
        let mut already_sorted = true;
        for (idx, tri) in self.tris.iter().enumerate() {
            let key = f32_sort_key(tri.z[0].min(tri.z[1]).min(tri.z[2]));
            if idx == 0 {
                first_key = key;
                prev_key = key;
            } else {
                key_diff |= key ^ first_key;
                if key < prev_key {
                    already_sorted = false;
                }
                prev_key = key;
            }
            self.sort_a.push(((key as u64) << 32) | idx as u64);
        }
        if already_sorted {
            self.sort_a.clear();
            self.sort_b.clear();
            self.sort_active = false;
            return;
        }
        if n <= SORT_INSERTION_MAX {
            for i in 1..n {
                let Some(&cur) = self.sort_a.get(i) else {
                    continue;
                };
                let key = (cur >> 32) as u32;
                let mut j = i;
                while j > 0 {
                    let Some(&prev) = self.sort_a.get(j - 1) else {
                        break;
                    };
                    if (prev >> 32) as u32 <= key {
                        break;
                    }
                    if let Some(dst) = self.sort_a.get_mut(j) {
                        *dst = prev;
                    }
                    j -= 1;
                }
                if let Some(dst) = self.sort_a.get_mut(j) {
                    *dst = cur;
                }
            }
            self.sort_active = true;
            return;
        }
        self.sort_b.resize(n, 0);
        let mut src_is_a = true;
        let mut passes = 0u32;
        for shift in [0u32, 8, 16, 24] {
            if (key_diff >> shift) & 0xFF == 0 {
                continue;
            }
            self.radix_counts.fill(0);
            if src_is_a {
                radix_histogram(&self.sort_a, &mut self.radix_counts[..], shift);
            } else {
                radix_histogram(&self.sort_b, &mut self.radix_counts[..], shift);
            }
            let mut sum = 0u32;
            for slot in self.radix_counts.iter_mut() {
                let count = *slot;
                *slot = sum;
                sum += count;
            }
            if src_is_a {
                radix_scatter(
                    &self.sort_a,
                    &mut self.sort_b,
                    &mut self.radix_counts[..],
                    shift,
                );
            } else {
                radix_scatter(
                    &self.sort_b,
                    &mut self.sort_a,
                    &mut self.radix_counts[..],
                    shift,
                );
            }
            src_is_a = !src_is_a;
            passes += 1;
        }
        if passes % 2 == 1 {
            core::mem::swap(&mut self.sort_a, &mut self.sort_b);
        }
        self.sort_b.clear();
        self.sort_active = true;
    }

    /// Builds the flat CSR tile bins from the pass-1 counts and triangle tile ranges.
    pub(super) fn build_bins(&mut self, tile_count: usize, tiles_x: i32) {
        if self.bin_offsets.len() < tile_count + 1 {
            self.bin_offsets.resize(tile_count + 1, 0);
        }
        if self.bin_cursor.len() < tile_count {
            self.bin_cursor.resize(tile_count, 0);
        }
        let mut acc = 0u64;
        {
            let counts = &mut self.bin_counts[..tile_count];
            let offsets = &mut self.bin_offsets[..tile_count + 1];
            let cursor = &mut self.bin_cursor[..tile_count];
            if let Some((first, rest)) = offsets.split_first_mut() {
                *first = 0;
                for ((offset, cursor), count) in rest.iter_mut().zip(cursor).zip(counts) {
                    let count = core::mem::take(count);
                    *cursor = acc as u32;
                    acc += count as u64;
                    *offset = acc as u32;
                }
            }
        }
        let total = acc as usize;
        if acc > u32::MAX as u64 || !self.bins_fit_scratch(total, tile_count) {
            self.bin_offsets.clear();
            self.bin_cursor.clear();
            self.bin_tris.clear();
            self.last_draw_oom = true;
            return;
        }
        if self.bin_tris.len() < total {
            if self
                .bin_tris
                .try_reserve_exact(total - self.bin_tris.len())
                .is_err()
            {
                self.bin_offsets.clear();
                self.bin_cursor.clear();
                self.bin_tris.clear();
                self.last_draw_oom = true;
                return;
            }
            self.bin_tris.resize(total, 0);
        }
        let cursor = &mut self.bin_cursor[..tile_count];
        let bin_tris = &mut self.bin_tris[..total];
        if self.sort_active {
            for &entry in &self.sort_a {
                let tri = entry as u32;
                if let Some(&range) = self.tri_tiles.get(tri as usize) {
                    scatter_tri_bins(cursor, bin_tris, tiles_x, tri, range);
                }
            }
        } else {
            for (tri, &range) in self.tri_tiles.iter().enumerate() {
                scatter_tri_bins(cursor, bin_tris, tiles_x, tri as u32, range);
            }
        }
    }

    /// True when the live scratch, including `total` bin entries, fits the cap.
    pub(super) fn bins_fit_scratch(&self, total: usize, tile_count: usize) -> bool {
        if self.max_scratch_bytes == usize::MAX {
            return true;
        }
        let bytes = (|| -> Option<usize> {
            let tris = self
                .tris
                .len()
                .checked_mul(core::mem::size_of::<PreparedTri>())?;
            let vary = self.vary.len().checked_mul(core::mem::size_of::<f32>())?;
            let tiles = self
                .tri_tiles
                .len()
                .checked_mul(core::mem::size_of::<TileRange>())?;
            let counts = tile_count.checked_mul(core::mem::size_of::<u32>())?;
            let bins = total.checked_mul(core::mem::size_of::<u32>())?;
            let sort_a = self
                .sort_a
                .capacity()
                .checked_mul(core::mem::size_of::<u64>())?;
            let sort_b = self
                .sort_b
                .capacity()
                .checked_mul(core::mem::size_of::<u64>())?;
            let proj = self
                .proj_verts
                .capacity()
                .checked_mul(core::mem::size_of::<ProjectedVert>())?;
            tris.checked_add(vary)?
                .checked_add(tiles)?
                .checked_add(counts)?
                .checked_add(bins)?
                .checked_add(sort_a)?
                .checked_add(sort_b)?
                .checked_add(proj)
        })();
        matches!(bytes, Some(bytes) if bytes <= self.max_scratch_bytes)
    }
}

#[cfg(test)]
mod indexed_tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::DepthState;

    const VS: &str = r#"#version 300 es
precision highp float;
layout(location=0) in vec4 a_clip;
layout(location=1) in vec4 a_color;
flat out vec4 v_flat;
out vec4 v_smooth;
void main() {
  v_flat = a_color;
  v_smooth = a_color * vec4(1.0, 0.5, 0.25, 1.0);
  gl_Position = a_clip;
}"#;
    const FS: &str = r#"#version 300 es
precision highp float;
flat in vec4 v_flat;
in vec4 v_smooth;
out vec4 fragColor;
void main() {
  fragColor = vec4(v_flat.rgb * 0.5 + v_smooth.rgb * 0.5, 1.0);
}"#;

    fn program() -> CompiledProgram {
        compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("program links")
    }

    fn state(w: u32, h: u32, depth: bool) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            depth: DepthState {
                test_enabled: depth,
                write_mask: depth,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            ..DrawState::default()
        }
    }

    fn push_row(out: &mut Vec<f32>, clip: [f32; 4], seed: f32, slots: usize) {
        out.extend_from_slice(&clip);
        out.push(1.0);
        for slot in 0..slots {
            let v = ((seed * 0.37 + slot as f32 * 0.11) * 7.0).fract();
            out.push(v * 0.8 + 0.1);
        }
    }

    fn expand(
        unique: &[f32],
        stride: usize,
        unique_len: usize,
        instances: usize,
        slots: &[u32],
    ) -> Vec<f32> {
        let mut out = Vec::new();
        for instance in 0..instances {
            let base = instance * unique_len;
            for &slot in slots {
                let at = (base + slot as usize) * stride;
                if let Some(row) = unique.get(at..at + stride) {
                    out.extend_from_slice(row);
                }
            }
        }
        out
    }

    fn render_expanded(
        prog: &CompiledProgram,
        st: &DrawState,
        expanded: &[f32],
        stride: usize,
        w: u32,
        h: u32,
    ) -> RenderTarget {
        let mut target = RenderTarget::new(w, h, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives_with(
            PrimitiveMode::Triangles,
            expanded,
            stride,
            prog,
            &[],
            &NullSampler,
            st,
            &mut target,
            &mut vm,
            Some(None),
            None,
        );
        target
    }

    #[allow(clippy::too_many_arguments)]
    fn render_indexed(
        prog: &CompiledProgram,
        st: &DrawState,
        unique: &[f32],
        stride: usize,
        slots: &[u32],
        unique_len: usize,
        instances: usize,
        w: u32,
        h: u32,
    ) -> RenderTarget {
        let mut target = RenderTarget::new(w, h, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_indexed_triangles_with(
            unique,
            stride,
            slots,
            unique_len,
            instances,
            prog,
            &[],
            &NullSampler,
            st,
            &mut target,
            &mut vm,
            None,
        );
        target
    }

    fn assert_same(a: &RenderTarget, b: &RenderTarget, what: &str) {
        assert_eq!(a.primary_rgba8(), b.primary_rgba8(), "{what} color");
        assert_eq!(a.depth, b.depth, "{what} depth");
    }

    #[test]
    fn indexed_closed_mesh_matches_expanded() {
        let prog = program();
        assert_ne!(prog.flat_varying_mask, 0, "flat varying must be active");
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let corners = [
            [-0.8f32, -0.8, 0.8, 1.0],
            [0.8, -0.8, 0.8, 1.0],
            [0.8, 0.8, 0.8, 1.0],
            [-0.8, 0.8, 0.8, 1.0],
            [-0.8, -0.8, -0.8, 1.0],
            [0.8, -0.8, -0.8, 1.0],
            [0.8, 0.8, -0.8, 1.0],
            [-0.8, 0.8, -0.8, 1.0],
        ];
        let indices = [
            0u32, 1, 2, 0, 2, 3, 1, 5, 6, 1, 6, 2, 5, 4, 7, 5, 7, 6, 4, 0, 3, 4, 3, 7, 3, 2, 6, 3,
            6, 7, 4, 5, 1, 4, 1, 0,
        ];
        for depth in [false, true] {
            for cull_mode in [
                CullMode::None,
                CullMode::Front,
                CullMode::Back,
                CullMode::FrontAndBack,
            ] {
                for front_face in [FrontFace::Ccw, FrontFace::Cw] {
                    for instances in [1usize, 3] {
                        let mut unique = Vec::new();
                        for instance in 0..instances {
                            let shift = (instance as f32 - 0.5) * 0.15;
                            for (vertex, corner) in corners.iter().enumerate() {
                                let clip = [
                                    corner[0] + shift,
                                    corner[1],
                                    corner[2] + instance as f32 * 0.05,
                                    corner[3],
                                ];
                                let seed = vertex as f32 + instance as f32 * 11.0;
                                push_row(&mut unique, clip, seed, slots);
                            }
                        }
                        let mut st = state(24, 24, depth);
                        st.cull_mode = cull_mode;
                        st.front_face = front_face;
                        let expanded = expand(&unique, stride, corners.len(), instances, &indices);
                        let want = render_expanded(&prog, &st, &expanded, stride, 24, 24);
                        let got = render_indexed(
                            &prog,
                            &st,
                            &unique,
                            stride,
                            &indices,
                            corners.len(),
                            instances,
                            24,
                            24,
                        );
                        let what = format!(
                            "depth={depth} cull={cull_mode:?} front={front_face:?} \
                             instances={instances}"
                        );
                        if cull_mode != CullMode::FrontAndBack {
                            assert!(
                                want.primary_rgba8().expect("rgba8").iter().any(|&b| b != 0),
                                "{what}: reference painted nothing"
                            );
                        }
                        assert_same(&want, &got, &what);
                    }
                }
            }
        }
    }

    #[test]
    fn indexed_rect_pair_fallback_matches_expanded() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let corners = [
            [-1.0f32, -1.0, 0.0, 1.0],
            [1.0, -1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [-1.0, 1.0, 0.0, 1.0],
        ];
        let mut unique = Vec::new();
        for (vertex, corner) in corners.iter().enumerate() {
            push_row(&mut unique, *corner, vertex as f32, slots);
        }
        let indices = [0u32, 1, 2, 0, 2, 3];
        let st = state(16, 16, false);
        let expanded = expand(&unique, stride, corners.len(), 1, &indices);
        let want = render_expanded(&prog, &st, &expanded, stride, 16, 16);
        let got = render_indexed(&prog, &st, &unique, stride, &indices, 4, 1, 16, 16);
        assert!(
            want.primary_rgba8().expect("rgba8").iter().any(|&b| b != 0),
            "indexed rect painted nothing"
        );
        assert_same(&want, &got, "4-vertex indexed rect");
    }

    #[test]
    fn indexed_clipped_triangles_match_expanded() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let clips = [
            [-0.8f32, -0.8, 0.0, 1.0],
            [0.8, -0.8, 0.0, 1.0],
            [0.0, 0.8, 0.0, 1.0],
            [-0.6, -0.6, -2.0, 1.0],
            [0.6, -0.6, -1.0, 1.0],
            [0.0, 0.7, 2.0, 1.0],
            [-0.8, 0.2, 0.0, -1.0],
            [0.8, 0.2, 0.0, 0.0],
            [-0.5, 0.0, 0.0, MIN_CLIP_W],
            [0.5, 0.0, 0.0, MIN_CLIP_W * 0.5],
            [0.2, 0.3, 0.0, 2e-6],
            [0.3, 0.2, 0.0, f32::INFINITY],
            [f32::NAN, 0.0, 0.0, 1.0],
            [f32::INFINITY, 0.0, 0.0, 1.0],
            [0.0, f32::NAN, 0.0, 1.0],
            [2.0, -0.5, 0.0, 1.0],
            [3.0, -0.5, 0.0, 1.0],
            [2.5, 0.5, 0.0, 1.0],
            [0.0, 0.0, f32::INFINITY, f32::INFINITY],
        ];
        let mut unique = Vec::new();
        for (vertex, clip) in clips.iter().enumerate() {
            push_row(&mut unique, *clip, vertex as f32, slots);
        }
        let indices = [
            0u32, 1, 2, 0, 1, 3, 0, 1, 4, 0, 1, 5, 6, 0, 1, 7, 0, 1, 8, 0, 1, 9, 0, 1, 10, 0, 1,
            11, 0, 1, 12, 0, 1, 13, 0, 1, 14, 0, 1, 15, 16, 17, 3, 4, 5, 8, 9, 10, 0, 2, 6, 0, 2,
            11, 18, 0, 1,
        ];
        for depth in [false, true] {
            let st = state(32, 32, depth);
            let expanded = expand(&unique, stride, clips.len(), 1, &indices);
            let want = render_expanded(&prog, &st, &expanded, stride, 32, 32);
            let got = render_indexed(
                &prog,
                &st,
                &unique,
                stride,
                &indices,
                clips.len(),
                1,
                32,
                32,
            );
            assert!(
                want.primary_rgba8().expect("rgba8").iter().any(|&b| b != 0),
                "clipped depth={depth}: reference painted nothing"
            );
            assert_same(&want, &got, &format!("clipped depth={depth}"));
        }
    }

    #[test]
    fn indexed_proj_verts_respect_scratch_budget() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let budget = 1024usize;
        let unique_len = 100usize;
        let mut unique = Vec::new();
        for vertex in 0..unique_len {
            let x = -0.9 + (vertex % 10) as f32 * 0.2;
            let y = -0.9 + (vertex / 10) as f32 * 0.2;
            push_row(&mut unique, [x, y, 0.0, 1.0], vertex as f32, slots);
        }
        let indices: Vec<u32> = (0..6u32).collect();
        let mut target = RenderTarget::new(8, 8, true, false).expect("target");
        let mut raster = Rasterizer::new();
        raster.set_max_scratch_bytes(budget);
        let mut vm = ShaderVm::new();
        let st = state(8, 8, true);
        raster.draw_indexed_triangles_with(
            &unique,
            stride,
            &indices,
            unique_len,
            1,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut target,
            &mut vm,
            None,
        );
        assert!(
            raster.last_draw_oom(),
            "over-budget projected batch must OOM"
        );
        assert!(
            raster.proj_verts.capacity() * core::mem::size_of::<ProjectedVert>() <= budget,
            "projected scratch exceeded the budget"
        );
        assert_eq!(
            target
                .primary_rgba8()
                .expect("rgba8")
                .iter()
                .filter(|&&b| b != 0)
                .count(),
            0,
            "rejected draw must paint nothing"
        );

        let mut small_unique = Vec::new();
        for vertex in 0..3usize {
            let clip = match vertex {
                0 => [-1.0, -1.0, 0.0, 1.0],
                1 => [3.0, -1.0, 0.0, 1.0],
                _ => [-1.0, 3.0, 0.0, 1.0],
            };
            push_row(&mut small_unique, clip, vertex as f32, slots);
        }
        let mut target = RenderTarget::new(8, 8, true, false).expect("target");
        let mut raster = Rasterizer::new();
        raster.set_max_scratch_bytes(budget);
        let mut vm = ShaderVm::new();
        raster.draw_indexed_triangles_with(
            &small_unique,
            stride,
            &[0u32, 1, 2],
            3,
            1,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut target,
            &mut vm,
            None,
        );
        assert!(!raster.last_draw_oom(), "small indexed draw must fit");
        assert!(
            raster.proj_verts.capacity() * core::mem::size_of::<ProjectedVert>() <= budget,
            "small projected scratch exceeded the budget"
        );
        let painted = target
            .primary_rgba8()
            .expect("rgba8")
            .iter()
            .filter(|&&b| b != 0)
            .count();
        assert!(painted > 0, "small indexed draw must paint pixels");
    }

    #[test]
    fn multi_draw_reuses_bin_buffers_without_reading_stale_tail() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let mut first = Vec::new();
        for i in 0..100usize {
            let x = -0.9 + (i % 10) as f32 * 0.18;
            let y = -0.9 + (i / 10) as f32 * 0.18;
            push_row(&mut first, [x, y, 0.0, 1.0], i as f32, slots);
            push_row(&mut first, [x + 0.15, y, 0.0, 1.0], i as f32 + 0.5, slots);
            push_row(&mut first, [x, y + 0.15, 0.0, 1.0], i as f32 + 0.25, slots);
        }
        let mut second = Vec::new();
        let corners = [
            [-1.0f32, 1.0, 0.0, 1.0],
            [-0.25, 1.0, 0.0, 1.0],
            [-1.0, 0.25, 0.0, 1.0],
            [0.25, -0.25, 0.0, 1.0],
            [1.0, -1.0, 0.0, 1.0],
            [0.25, -1.0, 0.0, 1.0],
        ];
        for (i, clip) in corners.iter().enumerate() {
            push_row(&mut second, *clip, i as f32, slots);
        }
        let first_st = state(128, 128, false);
        let mut target = RenderTarget::new(128, 128, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        raster.draw_primitives_with(
            PrimitiveMode::Triangles,
            &first,
            stride,
            &prog,
            &[],
            &NullSampler,
            &first_st,
            &mut target,
            &mut vm,
            Some(None),
            None,
        );
        assert!(raster.bin_tris.len() > 2, "first draw must populate bins");
        let mut target = RenderTarget::new(64, 64, true, false).expect("target");
        let second_st = state(64, 64, false);
        raster.draw_primitives_with(
            PrimitiveMode::Triangles,
            &second,
            stride,
            &prog,
            &[],
            &NullSampler,
            &second_st,
            &mut target,
            &mut vm,
            Some(None),
            None,
        );
        let tile_count = 4usize;
        let total = raster.bin_offsets[tile_count] as usize;
        assert_eq!(raster.tris.len(), 2);
        assert!(total >= 1, "second draw must bin its triangles");
        assert!(
            raster.bin_tris.len() > total,
            "bin_tris must keep its high-water length"
        );
        assert!(
            raster.bin_offsets.len() > tile_count + 1,
            "bin_offsets must keep its high-water length"
        );
        assert!(
            raster.bin_tris[..total]
                .iter()
                .all(|&tri| (tri as usize) < 2),
            "second draw bin must hold only its own triangles"
        );
        assert!(
            raster.bin_tris[total..].iter().any(|&tri| tri >= 2),
            "stale tail from the first draw must remain"
        );
        assert!(
            raster.bin_offsets[..=tile_count]
                .windows(2)
                .all(|pair| pair[0] <= pair[1]),
            "second draw offsets must be monotonic"
        );
        let mut fresh_target = RenderTarget::new(64, 64, true, false).expect("target");
        let mut fresh = Rasterizer::new();
        let mut fresh_vm = ShaderVm::new();
        fresh.draw_primitives_with(
            PrimitiveMode::Triangles,
            &second,
            stride,
            &prog,
            &[],
            &NullSampler,
            &second_st,
            &mut fresh_target,
            &mut fresh_vm,
            Some(None),
            None,
        );
        assert_eq!(
            target.primary_rgba8(),
            fresh_target.primary_rgba8(),
            "reused bins must render like a fresh rasterizer"
        );
        assert_eq!(target.depth, fresh_target.depth, "depth parity");
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_direct(
        raster: &mut Rasterizer,
        vm: &mut ShaderVm,
        prog: &CompiledProgram,
        st: &DrawState,
        target: &mut RenderTarget,
        mode: PrimitiveMode,
        vertices: &[f32],
        stride: usize,
    ) {
        raster.draw_primitives_with(
            mode,
            vertices,
            stride,
            prog,
            &[],
            &NullSampler,
            st,
            target,
            vm,
            Some(None),
            None,
        );
    }

    fn triangle_pair_rows(slots: usize) -> Vec<f32> {
        let corners = [
            [-1.0f32, 1.0, 0.0, 1.0],
            [-0.25, 1.0, 0.0, 1.0],
            [-1.0, 0.25, 0.0, 1.0],
            [0.25, -0.25, 0.0, 1.0],
            [1.0, -1.0, 0.0, 1.0],
            [0.25, -1.0, 0.0, 1.0],
        ];
        let mut rows = Vec::new();
        for (i, clip) in corners.iter().enumerate() {
            push_row(&mut rows, *clip, i as f32, slots);
        }
        rows
    }

    fn many_triangle_rows(slots: usize) -> Vec<f32> {
        let mut rows = Vec::new();
        for i in 0..100usize {
            let x = -0.9 + (i % 10) as f32 * 0.18;
            let y = -0.9 + (i / 10) as f32 * 0.18;
            push_row(&mut rows, [x, y, 0.0, 1.0], i as f32, slots);
            push_row(&mut rows, [x + 0.15, y, 0.0, 1.0], i as f32 + 0.5, slots);
            push_row(&mut rows, [x, y + 0.15, 0.0, 1.0], i as f32 + 0.25, slots);
        }
        rows
    }

    fn assert_bin_counts_clean(raster: &Rasterizer, what: &str) {
        assert!(
            raster.bin_counts.iter().all(|&count| count == 0),
            "{what} left non-zero bin counts"
        );
    }

    #[test]
    fn bin_counts_stay_clean_across_viewports_and_empty_draws() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let many = many_triangle_rows(slots);
        let pair = triangle_pair_rows(slots);
        let mut single = Vec::new();
        push_row(&mut single, [-0.5, -0.5, 0.0, 1.0], 1.0, slots);
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();

        let mut big_target = RenderTarget::new(128, 128, true, false).expect("target");
        let big_st = state(128, 128, true);
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &big_st,
            &mut big_target,
            PrimitiveMode::Triangles,
            &many,
            stride,
        );
        assert!(!raster.last_draw_oom(), "large draw must fit");
        assert_eq!(raster.bin_counts.len(), 16, "128x128 has 16 tiles");
        assert_bin_counts_clean(&raster, "large draw");

        let mut small_target = RenderTarget::new(64, 64, true, false).expect("target");
        let small_st = state(64, 64, false);
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &small_st,
            &mut small_target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        assert_eq!(raster.bin_counts.len(), 16, "high-water length is retained");
        assert_bin_counts_clean(&raster, "tiny draw after large draw");

        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &small_st,
            &mut small_target,
            PrimitiveMode::Triangles,
            &[],
            stride,
        );
        assert_bin_counts_clean(&raster, "empty vertex draw");

        let mut zero_target = RenderTarget::new(64, 64, true, false).expect("target");
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &small_st,
            &mut zero_target,
            PrimitiveMode::Triangles,
            &single,
            stride,
        );
        assert!(raster.tris.is_empty(), "one vertex emits no triangle");
        assert_bin_counts_clean(&raster, "zero-triangle draw");

        let mut wide_target = RenderTarget::new(256, 192, true, false).expect("target");
        let wide_st = state(256, 192, false);
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &wide_st,
            &mut wide_target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        assert_eq!(raster.bin_counts.len(), 48, "256x192 has 48 tiles");
        assert_bin_counts_clean(&raster, "grown viewport draw");
    }

    #[test]
    fn bin_counts_clean_after_partial_emit_oom_and_reuse_matches_fresh() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let many = many_triangle_rows(slots);
        let pair = triangle_pair_rows(slots);
        let tile_count = 16usize;
        let per_tri = Rasterizer::per_tri_scratch_bytes(slots).expect("per-tri scratch");
        let budget = tile_count * core::mem::size_of::<u32>() + per_tri * 4;
        let mut raster = Rasterizer::new();
        raster.set_max_scratch_bytes(budget);
        let mut vm = ShaderVm::new();
        let mut big_target = RenderTarget::new(128, 128, true, false).expect("target");
        let big_st = state(128, 128, false);
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &big_st,
            &mut big_target,
            PrimitiveMode::Triangles,
            &many,
            stride,
        );
        assert!(raster.last_draw_oom(), "over-budget draw must OOM");
        assert!(
            !raster.tris.is_empty() && raster.tris.len() < many.len() / (stride * 3),
            "OOM draw must commit some triangles before failing"
        );
        assert_eq!(raster.bin_counts.len(), tile_count);
        assert_bin_counts_clean(&raster, "partial emit OOM draw");

        raster.set_max_scratch_bytes(usize::MAX);
        let small_st = state(64, 64, false);
        let mut target = RenderTarget::new(64, 64, true, false).expect("target");
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &small_st,
            &mut target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        assert!(!raster.last_draw_oom(), "recovered draw must fit");
        assert_bin_counts_clean(&raster, "recovered draw");
        let mut fresh_target = RenderTarget::new(64, 64, true, false).expect("target");
        let mut fresh = Rasterizer::new();
        let mut fresh_vm = ShaderVm::new();
        draw_direct(
            &mut fresh,
            &mut fresh_vm,
            &prog,
            &small_st,
            &mut fresh_target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        assert_same(&target, &fresh_target, "recovered draw");
    }

    #[test]
    fn scratch_budget_counts_current_viewport_not_high_water() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let pair = triangle_pair_rows(slots);
        let mut single_tri = Vec::new();
        push_row(&mut single_tri, [-1.0, 1.0, 0.0, 1.0], 0.0, slots);
        push_row(&mut single_tri, [-0.25, 1.0, 0.0, 1.0], 1.0, slots);
        push_row(&mut single_tri, [-1.0, 0.25, 0.0, 1.0], 2.0, slots);
        let small_st = state(64, 64, false);
        let mut fresh_target = RenderTarget::new(64, 64, true, false).expect("target");
        let mut fresh = Rasterizer::new();
        let mut fresh_vm = ShaderVm::new();
        draw_direct(
            &mut fresh,
            &mut fresh_vm,
            &prog,
            &small_st,
            &mut fresh_target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        let total = fresh.bin_offsets[4] as usize;
        let live = fresh.tris.len() * core::mem::size_of::<PreparedTri>()
            + fresh.vary.len() * core::mem::size_of::<f32>()
            + fresh.tri_tiles.len() * core::mem::size_of::<TileRange>()
            + 4 * core::mem::size_of::<u32>()
            + total * core::mem::size_of::<u32>()
            + fresh.sort_a.capacity() * core::mem::size_of::<u64>()
            + fresh.sort_b.capacity() * core::mem::size_of::<u64>()
            + fresh.proj_verts.capacity() * core::mem::size_of::<ProjectedVert>();
        let budget = live + fresh.tris.len() * SORT_BYTES_PER_TRI;

        let mut high = Rasterizer::new();
        let mut high_vm = ShaderVm::new();
        let mut big_target = RenderTarget::new(128, 128, true, false).expect("target");
        let big_st = state(128, 128, false);
        draw_direct(
            &mut high,
            &mut high_vm,
            &prog,
            &big_st,
            &mut big_target,
            PrimitiveMode::Triangles,
            &single_tri,
            stride,
        );
        assert_eq!(high.bin_counts.len(), 16, "first draw sets high-water len");
        high.set_max_scratch_bytes(budget);
        let mut high_target = RenderTarget::new(64, 64, true, false).expect("target");
        draw_direct(
            &mut high,
            &mut high_vm,
            &prog,
            &small_st,
            &mut high_target,
            PrimitiveMode::Triangles,
            &pair,
            stride,
        );
        assert!(
            !high.last_draw_oom(),
            "high-water bin buffer must not shrink the live budget"
        );
        assert_same(&high_target, &fresh_target, "high-water tight budget");
    }

    #[test]
    fn points_lines_and_indexed_draws_keep_bin_counts_clean_and_match_fresh() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let corners = [
            [-1.0f32, -1.0, 0.0, 1.0],
            [1.0, -1.0, 0.0, 1.0],
            [1.0, 1.0, 0.0, 1.0],
            [-1.0, 1.0, 0.0, 1.0],
        ];
        let mut unique = Vec::new();
        for (i, clip) in corners.iter().enumerate() {
            push_row(&mut unique, *clip, i as f32, slots);
        }
        let indices = [0u32, 1, 2, 0, 2, 3];
        let expanded = expand(&unique, stride, 4, 1, &indices);
        let mut point = Vec::new();
        point.extend_from_slice(&[0.0, 0.0, 0.0, 1.0, 8.0]);
        for slot in 0..slots {
            point.push((slot as f32 * 0.13).fract() + 0.2);
        }
        let mut line = Vec::new();
        push_row(&mut line, [-0.8, -0.8, 0.0, 1.0], 1.0, slots);
        push_row(&mut line, [0.8, 0.8, 0.0, 1.0], 2.0, slots);
        let st = state(32, 32, false);
        let mut shared = Rasterizer::new();
        let mut shared_vm = ShaderVm::new();

        let mut indexed_target = RenderTarget::new(32, 32, true, false).expect("target");
        shared.draw_indexed_triangles_with(
            &unique,
            stride,
            &indices,
            4,
            1,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut indexed_target,
            &mut shared_vm,
            None,
        );
        let want_indexed = render_indexed(&prog, &st, &unique, stride, &indices, 4, 1, 32, 32);
        assert_bin_counts_clean(&shared, "indexed draw");
        assert_same(&indexed_target, &want_indexed, "indexed draw");
        assert!(
            indexed_target
                .primary_rgba8()
                .expect("rgba8")
                .iter()
                .any(|&b| b != 0),
            "indexed draw must paint pixels"
        );

        let mut tri_target = RenderTarget::new(32, 32, true, false).expect("target");
        draw_direct(
            &mut shared,
            &mut shared_vm,
            &prog,
            &st,
            &mut tri_target,
            PrimitiveMode::Triangles,
            &expanded,
            stride,
        );
        let want_tri = render_expanded(&prog, &st, &expanded, stride, 32, 32);
        assert_bin_counts_clean(&shared, "non-indexed draw");
        assert_same(&tri_target, &want_tri, "non-indexed draw");

        let mut point_target = RenderTarget::new(32, 32, true, false).expect("target");
        draw_direct(
            &mut shared,
            &mut shared_vm,
            &prog,
            &st,
            &mut point_target,
            PrimitiveMode::Points,
            &point,
            stride,
        );
        let mut want_point = RenderTarget::new(32, 32, true, false).expect("target");
        let mut fresh = Rasterizer::new();
        let mut fresh_vm = ShaderVm::new();
        draw_direct(
            &mut fresh,
            &mut fresh_vm,
            &prog,
            &st,
            &mut want_point,
            PrimitiveMode::Points,
            &point,
            stride,
        );
        assert_bin_counts_clean(&shared, "points draw");
        assert_same(&point_target, &want_point, "points draw");

        let mut line_target = RenderTarget::new(32, 32, true, false).expect("target");
        draw_direct(
            &mut shared,
            &mut shared_vm,
            &prog,
            &st,
            &mut line_target,
            PrimitiveMode::Lines,
            &line,
            stride,
        );
        let mut want_line = RenderTarget::new(32, 32, true, false).expect("target");
        let mut fresh_vm = ShaderVm::new();
        let mut fresh = Rasterizer::new();
        draw_direct(
            &mut fresh,
            &mut fresh_vm,
            &prog,
            &st,
            &mut want_line,
            PrimitiveMode::Lines,
            &line,
            stride,
        );
        assert_bin_counts_clean(&shared, "lines draw");
        assert_same(&line_target, &want_line, "lines draw");
    }

    #[test]
    fn draws_that_emit_no_triangles_keep_bins_clean() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let corners = [
            [-0.5f32, -0.5, 0.0, 1.0],
            [0.5, -0.5, 0.0, 1.0],
            [0.0, 0.5, 0.0, 1.0],
        ];
        let mut rows = Vec::new();
        for (i, clip) in corners.iter().enumerate() {
            push_row(&mut rows, *clip, i as f32, slots);
        }
        let mut culled_st = state(64, 64, false);
        culled_st.cull_mode = CullMode::FrontAndBack;
        let mut target = RenderTarget::new(64, 64, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &culled_st,
            &mut target,
            PrimitiveMode::Triangles,
            &rows,
            stride,
        );
        assert!(raster.tris.is_empty(), "culled triangle must emit nothing");
        assert!(!raster.last_draw_oom(), "culled draw must not OOM");
        assert_bin_counts_clean(&raster, "culled draw");
        assert!(
            target
                .primary_rgba8()
                .expect("rgba8")
                .iter()
                .all(|&b| b == 0),
            "culled draw painted pixels"
        );

        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &culled_st,
            &mut target,
            PrimitiveMode::Triangles,
            &[],
            stride,
        );
        assert_bin_counts_clean(&raster, "empty vertex draw");
        assert!(!raster.last_draw_oom(), "empty draw must not OOM");
    }

    #[test]
    fn multi_tile_clipped_draw_bins_and_matches_untiled_reference() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let clips = [
            [-1.5f32, -1.5, 0.0, 1.0],
            [1.5, -1.5, 0.0, 1.0],
            [0.0, 1.5, 0.0, 1.0],
        ];
        let mut rows = Vec::new();
        for (i, clip) in clips.iter().enumerate() {
            push_row(&mut rows, *clip, i as f32, slots);
        }
        let st = state(96, 64, true);
        let mut target = RenderTarget::new(96, 64, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &st,
            &mut target,
            PrimitiveMode::Triangles,
            &rows,
            stride,
        );
        assert!(!raster.last_draw_oom(), "clipped draw must fit");
        assert_eq!(raster.tris.len(), 1, "one clipped triangle expected");
        let tiles_x = (96 + TILE_SIZE - 1) / TILE_SIZE;
        let tiles_y = (64 + TILE_SIZE - 1) / TILE_SIZE;
        let tile_count = (tiles_x * tiles_y) as usize;
        let total = raster.bin_offsets[tile_count] as usize;
        assert!(
            total > 1 && total <= tile_count,
            "clipped triangle must span several tiles, got {total}"
        );
        assert!(
            raster.bin_offsets[..=tile_count]
                .windows(2)
                .all(|pair| pair[0] <= pair[1]),
            "bin offsets must be monotonic"
        );
        assert!(
            raster.bin_tris[..total].iter().all(|&tri| tri == 0),
            "single triangle bin must hold only index 0"
        );
        assert_bin_counts_clean(&raster, "multi-tile clipped draw");
        assert!(
            target
                .primary_rgba8()
                .expect("rgba8")
                .iter()
                .any(|&b| b != 0),
            "clipped draw painted nothing"
        );

        let mut want_target = RenderTarget::new(96, 64, true, false).expect("target");
        let mut want = Rasterizer::new();
        want.set_force_untiled(true);
        let mut want_vm = ShaderVm::new();
        draw_direct(
            &mut want,
            &mut want_vm,
            &prog,
            &st,
            &mut want_target,
            PrimitiveMode::Triangles,
            &rows,
            stride,
        );
        assert_same(&target, &want_target, "multi-tile clipped draw");
    }

    #[test]
    fn sorted_bins_follow_z_order_and_match_unsorted_render() {
        let prog = program();
        let slots = (prog.total_varying_slots as usize).min(MAX_VARYING_SLOTS);
        let stride = CLIP_HEADER_FLOATS + slots;
        let base = [
            [-0.8f32, -0.8, 0.0, 1.0],
            [0.8, -0.8, 0.0, 1.0],
            [0.0, 0.8, 0.0, 1.0],
        ];
        let order = [5.0f32, 2.0, 7.0, 0.0, 4.0, 1.0, 6.0, 3.0];
        let mut rows = Vec::new();
        for (tri, slot) in order.iter().enumerate() {
            let z = -0.8 + slot * 0.1;
            for (v, p) in base.iter().enumerate() {
                push_row(&mut rows, [p[0], p[1], z, 1.0], (tri * 3 + v) as f32, slots);
            }
        }
        let st = state(32, 32, true);
        let mut target = RenderTarget::new(32, 32, true, false).expect("target");
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        draw_direct(
            &mut raster,
            &mut vm,
            &prog,
            &st,
            &mut target,
            PrimitiveMode::Triangles,
            &rows,
            stride,
        );
        assert!(!raster.last_draw_oom(), "sorted draw must fit");
        assert_eq!(raster.tris.len(), order.len());
        assert!(raster.sort_active, "front-to-back sort must be active");
        let tile_count = 1usize;
        let total = raster.bin_offsets[tile_count] as usize;
        assert_eq!(total, order.len(), "every triangle must bin in the tile");
        let mut prev_z = f32::NEG_INFINITY;
        for &tri in &raster.bin_tris[..total] {
            let z = raster.tris[tri as usize].z[0];
            assert!(z >= prev_z, "bins must run nearest-first");
            prev_z = z;
        }
        assert_bin_counts_clean(&raster, "sorted draw");

        let mut want_target = RenderTarget::new(32, 32, true, false).expect("target");
        let mut want = Rasterizer::new();
        want.set_front_to_back_sort(false);
        let mut want_vm = ShaderVm::new();
        draw_direct(
            &mut want,
            &mut want_vm,
            &prog,
            &st,
            &mut want_target,
            PrimitiveMode::Triangles,
            &rows,
            stride,
        );
        assert!(
            target
                .primary_rgba8()
                .expect("rgba8")
                .iter()
                .any(|&b| b != 0),
            "sorted draw painted nothing"
        );
        assert_same(&target, &want_target, "sorted draw");
    }
}
