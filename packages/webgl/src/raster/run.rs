// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

impl<'a> Raster<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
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
    ) -> Self {
        let fast_opaque = cache.is_some() && ctx.fast_opaque();
        let fast_opaque_discard = cache.is_some() && ctx.fast_opaque_discard();
        let opaque_untested = cache.is_some() && ctx.fast_opaque_untested();
        let color_is_rgba32f = matches!(
            target.colors[0].as_ref(),
            Some(plane) if plane.format() == ColorFormat::Rgba32F
        );
        let f32_single = cache.is_none()
            && color_is_rgba32f
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0);
        let native_kernel = if cache.is_some() || f32_single {
            native_kernel
        } else {
            None
        };
        let native_color = native_kernel.is_some_and(|k| k.writes_color());
        let native_discard = native_kernel.is_some_and(|k| k.uses_discard());
        let single_color = ctx.writes_color
            && ctx.color_outputs == 1
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4]
            && ctx.state.draw_buffers[0] == Some(0);
        let native_opaque = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && ctx.has_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let native_pack = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && (native_opaque || !ctx.state.depth.test_enabled);
        let f32_opaque = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4];
        let f32_additive = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.blend.enabled
            && is_one_one_add_blend(&ctx.state.blend)
            && ctx.state.color_mask == [true; 4];
        let f32_flush_kind = if f32_opaque {
            1
        } else if f32_additive {
            2
        } else {
            0
        };
        let opaque_const = cache.is_some()
            && single_color
            && ctx.has_depth
            && !native_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && ctx.state.depth.write_mask
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
            && (matches!(native_kernel, Some(NativeFragKernel::VaryingColor { .. }))
                || matches!(
                    ctx.fast_color,
                    Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
                ));
        let blend_fast = if cache.is_some() {
            ctx.blend_fast_kind()
        } else {
            BlendFastKind::None
        };
        let flush_depth_test = ctx.state.depth.test_enabled && ctx.has_depth;
        let flush_write_depth = flush_depth_test && ctx.state.depth.write_mask;
        let flush_depth_func = ctx.state.depth.func;
        let flush_alpha_or = if ctx.force_opaque_alpha {
            0xFF00_0000
        } else {
            0
        };
        let flush_vrs_2x2 = ctx.vrs_2x2;
        // A shader with derivatives or implicit-LOD sampling reads neighbouring quad lanes,
        // so it must keep the per-pixel path; the reflection flag survives compaction.
        let line_batch = ctx.line_batching
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && native_kernel.is_none()
            && !ctx.program.fs.reflection.needs_quad_neighbours;
        let lequal = ctx.state.depth.func == CompareFunc::Lequal;
        let read_only_zless = cache.is_some()
            && flush_depth_test
            && !ctx.state.stencil.enabled
            && !flush_write_depth
            && matches!(
                flush_depth_func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && (fast_opaque
                || (ctx.writes_color && ctx.uses_discard && discard_cached_commit(ctx))
                || blend_fast != BlendFastKind::None);
        let depth_only = cache.is_some()
            && !ctx.writes_color
            && !ctx.uses_discard
            && !ctx.state.stencil.enabled
            && flush_write_depth
            && matches!(flush_depth_func, CompareFunc::Less | CompareFunc::Lequal);
        let need_inv_w =
            ctx.vary_stride != 0 || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0;
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        let quad_path_a = !ctx.writes_color && !ctx.uses_discard;
        let quad_generic = !quad_path_a && ctx.fast_color.is_none();
        let quad_trivial = matches!(
            ctx.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        );
        let quad_skip_weights = !needs_z && (quad_path_a || quad_trivial);
        // 2x2 VRS covers the opaque, untested-opaque, and fast-blend tile paths whose flush
        // writes packed bytes. A quad-centre sample cannot reproduce discard, `gl_FragCoord`,
        // or `gl_FragDepth`; explicit screen-space derivatives are corrected by the coarse
        // packing's half derivative scale instead of disabling the rate reduction.
        let vrs = ctx.vrs_2x2
            && ctx.color_outputs <= 1
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && ctx.builtin_mask & FRAG_COORD_MASK == 0
            && ((cache.is_some()
                && !ctx.uses_discard
                && !ctx.frag_depth
                && (fast_opaque || opaque_untested || blend_fast != BlendFastKind::None))
                || (f32_single && (f32_opaque || f32_additive)));
        // A mipmapped or dual-filter sampler derives its LOD from lane spacing, and an
        // explicit `dFdx`/`dFdy`/`fwidth` reads it directly, so both pack as 4x4 super-quads
        // of 2-pixel-spaced centres; every other draw keeps the tight 16-independent-quad
        // packing with no helper lanes.
        let vrs_coarse = vrs
            && cache.is_some()
            && !matches!(
                ctx.state.depth.func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && (ctx.samplers.any_mip_or_dual_filter()
                || ctx.program.fs.uses_explicit_derivatives());
        // Without a depth test no depth write can happen, so the tile cache must not
        // load or store the depth plane for the untested opaque or blend paths.
        if ctx.fast_opaque_untested()
            || ((native_pack || blend_fast != BlendFastKind::None) && !ctx.state.depth.test_enabled)
        {
            ctx.cache.depth_load = false;
            ctx.cache.depth_store = false;
        }
        let ctx: &'a DrawCtx<'a> = ctx;
        hiz.written = [0; 16];
        hiz.written_z = [0.0; 16];
        hiz.tri_blocks = 0;
        hiz.tainted = false;
        Self {
            ctx,
            tris,
            vary,
            batch,
            target,
            cache,
            vm,
            hiz,
            consts,
            tile,
            zless: ZlessTri::default(),
            vm_ready: false,
            fast_opaque,
            fast_opaque_discard,
            opaque_untested,
            blend_fast,
            flush_depth_test,
            flush_write_depth,
            flush_depth_func,
            flush_alpha_or,
            flush_vrs_2x2,
            need_inv_w,
            needs_z,
            quad_path_a,
            quad_generic,
            quad_skip_weights,
            lequal,
            read_only_zless,
            depth_only,
            native_kernel,
            native_opaque,
            native_pack,
            f32_flush_kind,
            opaque_const,
            hiz_track: false,
            line_batch,
            vrs,
            vrs_coarse,
            #[cfg(test)]
            store_rows_written: 0,
            #[cfg(test)]
            color_rows_loaded: 0,
            #[cfg(test)]
            solid_path_tiles: 0,
            #[cfg(test)]
            discard_full_quads: 0,
            #[cfg(test)]
            vrs_quads_pushed: 0,
            #[cfg(test)]
            vrs_sub_quads: 0,
            #[cfg(test)]
            hiz_tiles_skipped: 0,
            #[cfg(test)]
            persistent_hiz: true,
            #[cfg(test)]
            force_scalar_frag_depth: false,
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

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn run(&mut self, bin_tris: &[u32], bin_offsets: &[u32], tiles_x: i32) {
        if tiles_x <= 0 {
            return;
        }
        for (i, pair) in bin_offsets.windows(2).enumerate() {
            let [start, end] = pair else { continue };
            let start = *start as usize;
            let end = *end as usize;
            if start >= end {
                continue;
            }
            let tx = i as i32 % tiles_x;
            let ty = i as i32 / tiles_x;
            self.run_tile(bin_tris, tx, ty, start, end);
        }
    }

    /// Rasterizes one tile's bin: loads its rows, walks the selected triangle path, then
    /// stores the dirty rows and updates the persistent Hi-Z bound.
    #[inline(never)]
    pub(super) fn run_tile(
        &mut self,
        bin_tris: &[u32],
        tx: i32,
        ty: i32,
        start: usize,
        end: usize,
    ) {
        let tris = self.tris;
        let clip = self.ctx.clip;
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        let fast_solid = self.cache.is_some() && self.ctx.fast_solid_or_stencil();
        let fast_opaque = self.fast_opaque;
        let fast_opaque_discard = self.fast_opaque_discard;
        let opaque_untested = self.opaque_untested;
        let native_opaque = self.native_opaque;
        let read_only_zless = self.read_only_zless;
        let depth_only = self.depth_only;
        // Blended, untested draws need no per-quad depth work, so they share the cheap
        // coverage loop; unlike opaque draws they must still load the destination color.
        let blend_untested =
            self.blend_fast != BlendFastKind::None && !self.ctx.state.depth.test_enabled;
        // Float draws bypass the cache, so their opaque and additive passes share the
        // untested walk too while no depth test is active.
        let f32_untested = self.f32_flush_kind != 0 && !self.ctx.state.depth.test_enabled;
        #[cfg(test)]
        let f32_untested = f32_untested && !self.force_vrs_generic;
        // Opaque depth-tested MRT draws without a cache still share the SIMD early-Z walk,
        // testing against the target depth plane and letting `flush_mrt` batch the writes.
        let mrt_opaque_zless = self.ctx.color_outputs > 1
            && self.ctx.writes_color
            && !self.ctx.uses_discard
            && !self.ctx.frag_depth
            && !self.ctx.state.stencil.enabled
            && !self.ctx.state.blend.enabled
            && self.ctx.state.color_mask == [true; 4]
            && self.ctx.has_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let sampled_opaque = if self.cache.is_some() && self.ctx.opaque_direct_color {
            self.ctx.fast_color.and_then(|fast| match fast {
                TrivialFragment::Sampled2D {
                    sampler_slot,
                    uv_varying_slot,
                } => Some((sampler_slot, uv_varying_slot)),
                _ => None,
            })
        } else {
            None
        };
        // The untested opaque path touches color only, so a lone full-tile triangle can
        // shade into an unloaded tile and store it back without a 4 KB color load.
        let color_only = self.ctx.cache.color
            && !self.ctx.cache.depth_load
            && !self.ctx.cache.depth_store
            && !self.ctx.cache.stencil_load
            && !self.ctx.cache.stencil_store;
        let tile = Rect {
            x: clip.x + tx * TILE_SIZE,
            y: clip.y + ty * TILE_SIZE,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        *self.tile = tile;
        if let Some(cache) = self.cache.as_mut() {
            cache.reset_dirty();
        }
        self.hiz_track = false;
        self.hiz.written = [0; 16];
        self.hiz.written_z = [0.0; 16];
        self.hiz.tri_blocks = 0;
        self.hiz.tainted = false;
        // One slice covers every triangle in this tile, so the loops index it unchecked.
        let Some(bin) = bin_tris.get(start..end) else {
            return;
        };
        // Only the rows any binned triangle touches need loading and storing.
        let th = (self.target.height as i32 - tile.y).clamp(0, TILE_SIZE);
        let mut row_min = TILE_SIZE;
        let mut row_max = 0;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let lo = (tri.min[1].max(tile.y) - tile.y).clamp(0, TILE_SIZE);
            let hi = (tri.max[1].min(tile.y + th) - tile.y).clamp(0, TILE_SIZE);
            if lo < row_min {
                row_min = lo;
            }
            if hi > row_max {
                row_max = hi;
            }
        }
        if row_min >= row_max {
            return;
        }
        // A persisted 8x8 bound can prove the whole tile dead before any plane traffic.
        if persistent
            && (tile.x & (TILE_SIZE - 1)) == 0
            && (tile.y & (TILE_SIZE - 1)) == 0
            && self.hiz_rejectable()
        {
            let tx = (tile.x / TILE_SIZE) as usize;
            let ty = (tile.y / TILE_SIZE) as usize;
            let has_hiz = if let Some(cache) = self.cache.as_mut() {
                match self.target.tile_hiz_max(tx, ty) {
                    Some(hiz) => {
                        cache.hiz_max = hiz;
                        true
                    }
                    None => false,
                }
            } else {
                false
            };
            let occluded = has_hiz
                && self
                    .cache
                    .as_ref()
                    .is_some_and(|cache| self.bin_occluded(bin, tris, tile, &cache.hiz_max));
            if occluded {
                #[cfg(test)]
                {
                    self.hiz_tiles_skipped += 1;
                }
                return;
            }
        }
        let covers_tile = |t: u32| {
            tris.get(t as usize).is_some_and(|tri| {
                tri_covers_tile(tri, tile, clip, width, height)
                    || rect_covers_tile(tri, tile, clip, width, height)
            })
        };
        let skip_load = color_only
            && ((opaque_untested
                && bin.len() == 1
                && bin.first().is_some_and(|&t| covers_tile(t)))
                || (sampled_opaque.is_some() && bin.iter().any(|&t| covers_tile(t))));
        if !skip_load {
            self.load_tile_rows(row_min, row_max, bin.len());
        } else if let Some(cache) = self.cache.as_mut() {
            // The full-tile overwrite writes every row, so no color load is needed.
            cache.loaded_color = u32::MAX;
        }
        if self.vrs_coarse {
            // Coarse packing only pays when a triangle spans whole super-quads, so the
            // tile switches to the per-quad fast paths for the narrow ones. The mode
            // switch flushes once per transition, never once per triangle.
            self.run_vrs_tile(bin, tris, tile);
            self.flush();
            self.vrs = true;
        } else if fast_solid {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[2 | usize::from(self.lequal)](self, tri, tile, 0);
            }
        } else if depth_only {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[8 | usize::from(self.lequal)](self, tri, tile, 0);
            }
        } else if read_only_zless {
            let code = match self.ctx.state.depth.func {
                CompareFunc::Equal => READ_ONLY_EQUAL as usize,
                CompareFunc::Greater => READ_ONLY_GREATER as usize,
                _ => READ_ONLY_GEQUAL as usize,
            };
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                READ_ONLY_TILE_WALK[code](self, tri, tile, 0);
            }
            self.flush();
        } else if fast_opaque && self.ctx.state.depth.func != CompareFunc::Equal {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if fast_opaque_discard {
            // Cutout draws share the early-Z loop: a fragment that fails the depth
            // test writes nothing whether or not it would discard, so rejecting it
            // early is exact; `flush_discard_cached` re-tests after the shader runs.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if native_opaque || self.opaque_const {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if opaque_untested || blend_untested || f32_untested {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                self.tile_tri_opaque_untested(tri, tile);
            }
            self.flush();
        } else if self.blend_fast != BlendFastKind::None
            && self.ctx.has_depth
            && !self.ctx.frag_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            // Fast-blend draws with an early-Z-capable depth func share the opaque
            // early-Z walk; `flush` re-tests depth and blends in draw order.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if mrt_opaque_zless {
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if let Some((sampler_slot, uv_varying_slot)) = sampled_opaque {
            let aux = u32::from(sampler_slot) | (u32::from(uv_varying_slot) << 8);
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[4 | usize::from(self.lequal)](self, tri, tile, aux);
            }
        } else {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                if tri.is_rect() {
                    self.tile_tri_opaque_untested_rect(tri, tile);
                } else {
                    self.tile_tri_generic(tri, tile);
                }
            }
            self.flush();
        }
        self.store_tile_rows(row_min, row_max);
        self.persist_tile_hiz(tile);
    }

    /// True when the depth test can reject every fragment of this draw, so a whole tile can
    /// be skipped without touching color, depth, or stencil. Blend and discard are irrelevant:
    /// a fragment that fails the depth test writes nothing either way.
    pub(super) fn hiz_rejectable(&self) -> bool {
        self.cache.is_some()
            && self.ctx.has_depth
            && !self.ctx.state.stencil.enabled
            && !self.ctx.frag_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
    }

    /// True when every binned triangle is conservatively behind `hiz` over the 8x8 blocks
    /// its clipped tile box touches, so no fragment of the tile can pass the depth test.
    pub(super) fn bin_occluded(
        &self,
        bin: &[u32],
        tris: &[PreparedTri],
        tile: Rect,
        hiz: &[f32; 16],
    ) -> bool {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let x0 = tri.min[0].max(tile.x);
            let x1 = tri.max[0].min(tile.x + tile.w);
            let y0 = tri.min[1].max(tile.y);
            let y1 = tri.max[1].min(tile.y + tile.h);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            // Interpolated depth is a convex combination of the vertex depths, so the minimum
            // plus the polygon offset is a lower bound on every fragment this triangle writes.
            if !(tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite()) {
                return false;
            }
            let min_z = (tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
            let bx0 = ((x0 - tile.x) >> 3) as usize;
            let bx1 = ((x1 - 1 - tile.x) >> 3) as usize;
            let by0 = ((y0 - tile.y) >> 3) as usize;
            let by1 = ((y1 - 1 - tile.y) >> 3) as usize;
            for by in by0..=by1 {
                for bx in bx0..=bx1 {
                    if !hiz_rejects(min_z, hiz[((by << 2) | bx) & 15], lequal) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Keeps the target's persistent bound in step with the depth this tile stored. A
    /// `LESS`/`LEQUAL` draw can only lower depth, so a full-tile bound stays valid; any other
    /// depth function can raise it and must drop every overlapping grid tile's bound.
    pub(super) fn persist_tile_hiz(&mut self, tile: Rect) {
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        if !persistent {
            return;
        }
        let ctx = self.ctx;
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let dirty = cache.dirty_depth != 0;
        let valid = cache.hiz_valid && cache.hiz_full;
        let blocks = cache.hiz_max;
        let tainted = self.hiz.tainted;
        let write_depth =
            ctx.state.depth.test_enabled && ctx.state.depth.write_mask && ctx.has_depth;
        if !dirty || !write_depth {
            return;
        }
        let monotone = matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        );
        // A non-finite depth stored as 1.0, or a depth function that can raise depth, can
        // exceed the bound this tile inherited, so both must drop the target's bound.
        if tainted || !monotone {
            self.invalidate_hiz_rect(tile);
            return;
        }
        // An off-grid tile cannot map to one persistent bound, but a depth-decreasing draw
        // never exceeds the bound the target already holds, so leaving it is sound.
        if !valid || (tile.x & (TILE_SIZE - 1)) != 0 || (tile.y & (TILE_SIZE - 1)) != 0 {
            return;
        }
        let tx = (tile.x / TILE_SIZE) as usize;
        let ty = (tile.y / TILE_SIZE) as usize;
        self.target.set_tile_hiz_max(tx, ty, blocks);
    }

    /// Drops every persistent bound whose grid tile overlaps the 32x32 draw `tile`.
    pub(super) fn invalidate_hiz_rect(&mut self, tile: Rect) {
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let x0 = tile.x.max(0);
        let y0 = tile.y.max(0);
        let x1 = (tile.x + tile.w).min(width);
        let y1 = (tile.y + tile.h).min(height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let tx0 = (x0 / TILE_SIZE) as usize;
        let tx1 = ((x1 - 1) / TILE_SIZE) as usize;
        let ty0 = (y0 / TILE_SIZE) as usize;
        let ty1 = ((y1 - 1) / TILE_SIZE) as usize;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                self.target.invalidate_tile_hiz(tx, ty);
            }
        }
    }

    /// Early-Z opaque loop over one tile's bin, monomorphized per depth func so `LESS`
    /// keeps its strict compare and only `LEQUAL` pays for the equal case.
    pub(super) fn tile_bin_opaque_zless(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            if lequal {
                self.tile_tri_opaque_zless::<true>(tri, tile);
            } else {
                self.tile_tri_opaque_zless::<false>(tri, tile);
            }
        }
    }

    /// Tile-local color rows already loaded into the cache, or all rows without a cache.
    #[inline(always)]
    pub(super) fn cache_loaded_color(&self) -> u32 {
        match self.cache.as_ref() {
            Some(cache) => cache.loaded_color,
            None => u32::MAX,
        }
    }

    /// Loads any of the requested tile-local color rows the cache has not loaded yet.
    #[inline(always)]
    pub(super) fn ensure_color_rows(&mut self, row_mask: u32) {
        let missing = row_mask & !self.cache_loaded_color();
        if missing != 0 {
            self.load_color_rows_slow(missing);
        }
    }

    /// Cold path of `ensure_color_rows`: copies only the missing rows from the target.
    #[inline(never)]
    pub(super) fn load_color_rows_slow(&mut self, missing: u32) {
        let loaded = {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            load_color_rows(cache, self.target, *self.tile, missing)
        };
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        #[cfg(not(test))]
        {
            let _ = loaded;
        }
    }

    /// Loads this tile's touched rows into the L1 cache, when the cache is in use.
    pub(super) fn load_tile_rows(&mut self, row_min: i32, row_max: i32, bin_len: usize) {
        let ctx = self.ctx;
        let tile = *self.tile;
        #[cfg(test)]
        let persistent = self.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        if let Some(cache) = self.cache.as_mut() {
            load_tile(
                cache,
                self.target,
                tile,
                ctx,
                row_min,
                row_max,
                bin_len,
                persistent,
            );
        }
        let write_depth = self.ctx.state.depth.test_enabled && self.ctx.state.depth.write_mask;
        // A discarded fragment writes no depth, so a full quad's `ok_bits` cannot prove
        // the block was overwritten; only non-discard draws may tighten the bound. Tracking
        // also runs without a bound, so a non-finite write can still taint the tile.
        self.hiz_track = write_depth && !self.ctx.uses_discard && self.cache.is_some();
    }

    /// Writes back only the touched rows of the planes this draw could have modified.
    pub(super) fn store_tile_rows(&mut self, row_min: i32, row_max: i32) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let written = match self.cache.as_mut() {
            Some(cache) => store_tile(cache, self.target, tile, ctx, row_min, row_max),
            None => 0,
        };
        #[cfg(test)]
        {
            self.store_rows_written += written;
        }
        #[cfg(not(test))]
        {
            let _ = written;
        }
    }

    #[inline(always)]
    pub(super) fn test_px(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        if let Some(cache) = self.cache.as_mut() {
            let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
            test_pixel_cache(ctx, cache, idx, depth, front)
        } else {
            let idx = py as usize * self.target.width as usize + px as usize;
            test_pixel(ctx.state, self.target, idx, depth, front)
        }
    }

    #[inline(always)]
    pub(super) fn test_px_cache(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        let Some(cache) = self.cache.as_mut() else {
            return false;
        };
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        test_pixel_cache(ctx, cache, idx, depth, front)
    }

    /// Commits one scalar color output; the caller already loaded the color rows.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_color(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                r.to_bits(),
                g.to_bits(),
                b.to_bits(),
                a.to_bits(),
                count,
            );
        }
    }

    /// Commits up to four MRT outputs; the caller already loaded the color rows.
    #[inline(always)]
    pub(super) fn commit_px_mrt(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        lane: usize,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if self.cache.is_some() {
            let (r, g, b, a) = batch_out_rgba(self.batch, 0, lane);
            self.commit_px_mrt_cached(px, py, depth, front, r, g, b, a, count);
        } else {
            write_pixel_mrt(
                ctx.state,
                self.target,
                idx,
                depth,
                front,
                self.batch,
                lane,
                count,
            );
        }
    }

    /// Cold cached-MRT commit; MRT draws bypass the tile cache in practice.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_mrt_cached(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        if ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_fast(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        color: [f32; 4],
        packed: [u8; 4],
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if cached && ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache_fast(ctx, cache, idx, depth, front, color, packed, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                color[0].to_bits(),
                color[1].to_bits(),
                color[2].to_bits(),
                color[3].to_bits(),
                count,
            );
        }
    }

    /// Marks the batch as spanning triangles when the previous triangle left quads queued.
    #[inline(always)]
    pub(super) fn begin_tri(&mut self) {
        debug_assert_eq!(
            self.batch.vrs_stage_len, 0,
            "VRS stage must be flushed before a tri"
        );
        self.batch.multi_tri |= self.pending_len() > 0;
    }

    /// Walks one tile's bin, keeping coarse VRS for triangles that span most of a tile and
    /// the per-quad fast paths for the rest. A narrow triangle costs three helper lanes per
    /// super-quad, so shading it at full resolution is cheaper.
    pub(super) fn run_vrs_tile(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            if tri.is_rect() {
                if self.vrs {
                    self.flush();
                    self.vrs = false;
                }
                self.tile_tri_opaque_untested_rect(tri, tile);
                continue;
            }
            let x0 = tri.min[0].max(tile.x);
            let x1 = tri.max[0].min(tile.x + tile.w);
            let y0 = tri.min[1].max(tile.y);
            let y1 = tri.max[1].min(tile.y + tile.h);
            // One axis must span most of a tile: a small triangle fills few super-quads, so
            // its four helper lanes cost more than the per-quad walk it replaces.
            let wide = x1 - x0 >= VRS_COARSE_MIN
                && y1 - y0 >= VRS_COARSE_MIN
                && (x1 - x0 >= VRS_COARSE_SPAN || y1 - y0 >= VRS_COARSE_SPAN);
            if wide {
                if !self.vrs {
                    self.flush();
                    self.vrs = true;
                }
                TILE_WALK[usize::from(self.lequal)](self, tri, tile, 0);
            } else {
                if self.vrs {
                    self.flush();
                    self.vrs = false;
                }
                self.tile_tri_quad(tri, tile);
            }
        }
    }

    /// Per-quad dispatch for a draw whose VRS packing is currently off: the early-Z opaque
    /// walk, the untested sibling, or the early-Z walk with the fast blend flush.
    pub(super) fn tile_tri_quad(&mut self, tri: &PreparedTri, tile: Rect) {
        let tested = self.ctx.state.depth.test_enabled;
        if self.fast_opaque || self.fast_opaque_discard {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else if self.opaque_untested || !tested {
            self.tile_tri_opaque_untested(tri, tile);
        } else if self.blend_fast != BlendFastKind::None
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else {
            self.tile_tri_generic(tri, tile);
        }
    }

    /// Monomorphizes the early-Z walk on the draw's depth func.
    #[inline(always)]
    pub(super) fn tile_tri_opaque_zless_any(&mut self, tri: &PreparedTri, tile: Rect) {
        if self.lequal {
            self.tile_tri_opaque_zless::<true>(tri, tile);
        } else {
            self.tile_tri_opaque_zless::<false>(tri, tile);
        }
    }
}
