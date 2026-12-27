// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Merges the blocks a VRS flush fully overwrote into the tile Hi-Z bound, four at a time.
/// Each lane picks the same operand as `f32::min` for NaN, equal, and signed-zero inputs.
#[inline(always)]
fn merge_hiz_written(cache: &mut TileCache, hiz_written: &[u64; 16], hiz_written_z: &[f32; 16]) {
    let written = hiz_written.as_chunks::<4>().0;
    let zs = hiz_written_z.as_chunks::<4>().0;
    let maxes = cache.hiz_max.as_chunks_mut::<4>().0;
    for ((w, z), max) in written.iter().zip(zs.iter()).zip(maxes.iter_mut()) {
        let full = Lane4::mask_from_bools([
            w[0] == u64::MAX,
            w[1] == u64::MAX,
            w[2] == u64::MAX,
            w[3] == u64::MAX,
        ]);
        let cur = Lane4::from_f32s(max[0], max[1], max[2], max[3]);
        let z = Lane4::from_f32s(z[0], z[1], z[2], z[3]);
        let pick_z = full.and(z.ne(z).not()).and(cur.ne(cur).or(cur.gt(z)));
        *max = Lane4::select(pick_z, z, cur).to_f32s();
    }
}

impl<'a> Raster<'a> {
    /// Path B: commits one quad without the VM, interpolating only used varyings.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fast_quad(
        &mut self,
        tri: &PreparedTri,
        trivial: TrivialFragment,
        px: [i32; 4],
        py: [i32; 4],
        w1: Lane4,
        w2: Lane4,
        iwc: &Triple,
        zs: &[f32; 4],
        ok_bits: u32,
    ) {
        let ctx = self.ctx;
        let count = ctx.color_outputs.min(1);
        match trivial {
            TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. } => {
                let color = ctx.fast_rgba.unwrap_or([0.0; 4]);
                let packed = ctx.fast_packed.unwrap_or([0; 4]);
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let depth = sanitize_depth(zs[i]);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
            TrivialFragment::VaryingColor { varying_slot } => {
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w_of(iwc, w1, w2));
                let pw1 = w1.mul(inv_inv_w);
                let pw2 = w2.mul(inv_inv_w);
                let s = varying_slot as usize;
                let base = tri.vary_base;
                let ch: [[f32; 4]; 4] = core::array::from_fn(|c| {
                    let slot = s + c;
                    if ctx.flat_mask != 0 && slot < 64 && (ctx.flat_mask >> slot) & 1 != 0 {
                        [vary_triple(self.vary, base, slot).0; 4]
                    } else {
                        interp_varying(self.vary, base, slot, pw1, pw2).to_f32s()
                    }
                });
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let color = [ch[0][i], ch[1][i], ch[2][i], ch[3][i]];
                    let depth = sanitize_depth(zs[i]);
                    let packed = force_alpha_packed(pack_u8x4(color), ctx.force_opaque_alpha);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
            TrivialFragment::Sampled2D {
                sampler_slot,
                uv_varying_slot,
            } => {
                let inv_inv_w = Lane4::splat_f32(1.0).div(inv_w_of(iwc, w1, w2));
                let pw1 = w1.mul(inv_inv_w);
                let pw2 = w2.mul(inv_inv_w);
                let s = uv_varying_slot as usize;
                let base = tri.vary_base;
                let u = interp_varying(self.vary, base, s, pw1, pw2);
                let v = interp_varying(self.vary, base, s + 1, pw1, pw2);
                let sampled = ctx.samplers.sample_2d(sampler_slot, u, v);
                let ch: [[f32; 4]; 4] = core::array::from_fn(|c| sampled[c].to_f32s());
                for i in 0..4 {
                    if ok_bits & (1 << i) == 0 {
                        continue;
                    }
                    let color = [ch[0][i], ch[1][i], ch[2][i], ch[3][i]];
                    let depth = sanitize_depth(zs[i]);
                    let packed = force_alpha_packed(pack_u8x4(color), ctx.force_opaque_alpha);
                    self.commit_px_fast(
                        px[i],
                        py[i],
                        depth,
                        tri.front_facing,
                        color,
                        packed,
                        count,
                    );
                }
            }
        }
    }

    /// Tiny dispatcher: the opaque fast path stays here, secondary paths are cold calls.
    /// The `sink` write through `self` makes the optimizer treat the call as modifying
    /// `ZlessTri`, so quad loops reload its per-triangle vectors instead of spilling them
    /// across the call; `sink` is never read.
    #[inline(never)]
    pub(super) fn flush(&mut self) {
        debug_assert_eq!(
            self.batch.vrs_stage_len, 0,
            "VRS stage must be flushed before flush"
        );
        self.zless.sink = self.zless.sink.wrapping_add(1);
        let pending = if self.vrs {
            self.batch.vrs_quads
        } else {
            self.batch.quads
        };
        if pending == 0 {
            self.batch.multi_tri = false;
            return;
        }
        let cov = self.batch.cov;
        let early = self.batch.early_ok;
        let front = self.batch.front;
        // A depth-only kernel writes the early-Z depth and no color at all.
        let vrs = self.vrs;
        let depth_only = !vrs && matches!(self.native_kernel, Some(NativeFragKernel::DepthOnly));
        if vrs || depth_only {
            let code = usize::from(!vrs);
            EARLY_COLD_FLUSH[code](self, cov, early, front);
            self.reset_batch();
            return;
        }
        let ctx = self.ctx;
        // Opaque cached draws only need the lanes that passed early-Z, so the shader
        // result is packed straight into the tile with no MRT unpack.
        let opaque_path = self.fast_opaque || self.opaque_untested || self.native_pack;
        let write_mask = cov & early;
        if opaque_path && write_mask == 0 {
            self.reset_batch();
            return;
        }
        let alive_bits = if ctx.uses_discard {
            self.exec_frag_discard_bits(cov, front)
        } else {
            self.exec_frag(cov, front);
            cov
        };
        if self.f32_flush_kind != 0 {
            let code = usize::from(self.f32_flush_kind == 2);
            F32_TARGET_FLUSH[code](self, cov, early, front);
            self.reset_batch();
            return;
        }
        let lequal = usize::from(self.lequal);
        if opaque_path {
            HOT_FLUSH[lequal](self, write_mask, early, front);
            self.reset_batch();
            return;
        }
        if self.blend_fast != BlendFastKind::None {
            // A read-only depth buffer never changes inside the batch, so early-Z already
            // proved every live lane passes and the blend flush may skip re-testing depth.
            // With depth writes enabled, discard still defers its test and depth can move.
            let write_mask = if self.flush_write_depth && ctx.uses_discard {
                alive_bits
            } else {
                alive_bits & early
            };
            if write_mask != 0 {
                HOT_FLUSH[2 | lequal](self, write_mask, early, front);
            }
            self.reset_batch();
            return;
        }
        let discard = self.cache.is_some() && ctx.uses_discard && discard_cached_commit(ctx);
        let single = ctx.color_outputs <= 1;
        if discard {
            HOT_FLUSH[4 | lequal](self, alive_bits, early, front);
            self.reset_batch();
            return;
        }
        if single && !ctx.frag_depth {
            HOT_FLUSH[6 | lequal](self, alive_bits, early, front);
            self.reset_batch();
            return;
        }
        let code = if ctx.frag_depth {
            usize::from(!single)
        } else {
            2
        };
        LATE_COLD_FLUSH[code](self, alive_bits, early, front);
        self.reset_batch();
    }

    /// 2x2 VRS flush: one shader invocation shaded 16 quad centres; each centre colour is
    /// broadcast to every covered pixel of its quad, with full-resolution depth writes.
    #[inline(never)]
    pub(super) fn flush_vrs(&mut self) {
        let tile = *self.tile;
        let n = self.batch.vrs_quads.min(VRS_QUADS);
        let cov = self.batch.cov;
        let front = self.batch.front;
        self.exec_vrs(cov, front);
        let write_depth = self.flush_write_depth;
        let kind = self.blend_fast;
        let alpha_or = self.flush_alpha_or;
        // The bound is only tightened from blocks this draw completely overwrote, so the
        // written pixels and their highest depth are tracked per block and merged below.
        let track = write_depth && self.hiz_track;
        if self.cache.is_none() {
            if self.f32_flush_kind != 0 {
                VRS_F32_FLUSH[usize::from(self.f32_flush_kind == 2)](self);
            }
            return;
        }
        let rows = self.batch.vrs_rows;
        self.ensure_color_rows(rows);
        {
            let batch = &*self.batch;
            let Some(cache) = self.cache.as_deref_mut() else {
                return;
            };
            let hiz_written = &mut self.hiz.written;
            let hiz_written_z = &mut self.hiz.written_z;
            let code = usize::from(kind != BlendFastKind::None);
            let tainted = VRS_CACHE_FLUSH[code](
                cache,
                batch,
                tile.x,
                tile.y,
                n,
                write_depth,
                track,
                alpha_or,
                kind,
                hiz_written,
                hiz_written_z,
            );
            cache.dirty_color |= rows;
            if write_depth {
                cache.dirty_depth |= rows;
            }
            if track {
                if tainted {
                    self.hiz.tainted = true;
                    cache.hiz_valid = false;
                } else if cache.hiz_valid {
                    merge_hiz_written(cache, hiz_written, hiz_written_z);
                }
            }
        }
    }

    /// Runs the recognized non-discard native kernel, falling back to the VM when a slot is
    /// missing. Inlined into the fine flush so a 4-quad batch pays no extra call hop.
    #[inline(always)]
    pub(super) fn exec_frag(&mut self, cov: u32, front: bool) {
        if let Some(kernel) = self.native_kernel {
            if kernel.needs_aux() {
                if !kernel.uses_discard() && self.exec_frag_aux(kernel, cov) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return;
                }
            } else if !kernel.uses_discard() {
                let ctx = self.ctx;
                let active = mask16(cov);
                let Batch {
                    fs_in,
                    outs,
                    tape_regs,
                    ..
                } = &mut *self.batch;
                if kernel.eval_color_fast(
                    fs_in.as_slice(),
                    ctx.fs_uniforms,
                    ctx.samplers,
                    &self.fast_2d,
                    active,
                    &mut outs[..],
                    tape_regs,
                ) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return;
                }
            }
        }
        let _ = self.exec(cov, front);
    }

    /// Runs the fragment stage for a shader that may discard and returns the surviving lane
    /// bitmask directly, so the discard mask never round-trips through a 16-lane vector.
    #[inline(always)]
    pub(super) fn exec_frag_discard_bits(&mut self, cov: u32, front: bool) -> u32 {
        if let Some(kernel) = self.native_kernel {
            if kernel.uses_discard() {
                let ctx = self.ctx;
                let mut discard_mask = 0u16;
                if kernel.needs_aux() {
                    if self.exec_frag_aux_discard(kernel, cov, &mut discard_mask) {
                        #[cfg(test)]
                        {
                            self.native_evals += 1;
                        }
                        return cov & !u32::from(discard_mask);
                    }
                } else {
                    let active = mask16(cov);
                    let Batch {
                        fs_in,
                        outs,
                        tape_regs,
                        ..
                    } = &mut *self.batch;
                    if kernel.eval_color_discard_ctx_fast(
                        fs_in.as_slice(),
                        ctx.fs_uniforms,
                        ctx.samplers,
                        &self.fast_2d,
                        active,
                        &mut outs[..],
                        &mut discard_mask,
                        tape_regs,
                        None,
                    ) {
                        #[cfg(test)]
                        {
                            self.native_evals += 1;
                        }
                        return cov & !u32::from(discard_mask);
                    }
                }
            }
        }
        let alive = self.exec(cov, front);
        alive_bitmask(cov, alive)
    }

    /// Native kernel path for a tape that reads fragment builtins or derivatives. Outlined so
    /// the common flush keeps its frame and call sites unchanged.
    #[inline(never)]
    pub(super) fn exec_frag_aux(&mut self, kernel: &NativeFragKernel, cov: u32) -> bool {
        let ctx = self.ctx;
        let active = mask16(cov);
        let Batch {
            fs_in,
            outs,
            tape_regs,
            frag_x,
            frag_y,
            ..
        } = &mut *self.batch;
        let aux = TapeAux {
            frag_x: &*frag_x,
            frag_y: &*frag_y,
            deriv_scale: 1.0,
        };
        kernel.eval_color_ctx_fast(
            fs_in.as_slice(),
            ctx.fs_uniforms,
            ctx.samplers,
            &self.fast_2d,
            active,
            &mut outs[..],
            tape_regs,
            Some(&aux),
        )
    }

    /// Outlined discard + fragment-builtin native kernel entry so `exec_frag` keeps its
    /// common frame unchanged while deferred lighting passes run natively.
    #[inline(never)]
    pub(super) fn exec_frag_aux_discard(
        &mut self,
        kernel: &NativeFragKernel,
        cov: u32,
        discard_mask: &mut u16,
    ) -> bool {
        let ctx = self.ctx;
        let active = mask16(cov);
        let Batch {
            fs_in,
            outs,
            tape_regs,
            frag_x,
            frag_y,
            ..
        } = &mut *self.batch;
        let aux = TapeAux {
            frag_x: &*frag_x,
            frag_y: &*frag_y,
            deriv_scale: 1.0,
        };
        kernel.eval_color_discard_ctx_fast(
            fs_in.as_slice(),
            ctx.fs_uniforms,
            ctx.samplers,
            &self.fast_2d,
            active,
            &mut outs[..],
            discard_mask,
            tape_regs,
            Some(&aux),
        )
    }

    /// VRS sibling of `exec_frag`: a coarse batch samples through the biased LOD wrapper, so
    /// a mipmapped native kernel keeps the same half-derivative scale the VM would see.
    #[inline(never)]
    pub(super) fn exec_vrs(&mut self, cov: u32, front: bool) {
        if let Some(kernel) = self.native_kernel {
            if !matches!(kernel, NativeFragKernel::DepthOnly) && !kernel.uses_discard() {
                let ctx = self.ctx;
                let use_grad =
                    self.vrs && self.vrs_uv_slots.is_some() && self.fast_2d.gale_descs_ptr == 0;
                let use_coarse = self.vrs && self.vrs_coarse;
                let Batch {
                    fs_in,
                    outs,
                    tape_regs,
                    vrs_du_dx,
                    vrs_du_dy,
                    vrs_dv_dx,
                    vrs_dv_dy,
                    ..
                } = &mut *self.batch;
                let grad = if use_grad {
                    Some(Grad2DLodSampler::new(
                        ctx.samplers,
                        vrs_du_dx,
                        vrs_du_dy,
                        vrs_dv_dx,
                        vrs_dv_dy,
                    ))
                } else {
                    None
                };
                let coarse = use_coarse.then(|| CoarseLodSampler::new(ctx.samplers));
                let samplers: &dyn TextureSampler = match (&grad, &coarse) {
                    (Some(grad), _) => grad,
                    (None, Some(coarse)) => coarse,
                    (None, None) => ctx.samplers,
                };
                // Grad LOD and coarse quads both halve the lane derivative scale.
                let mut fast_2d = self.fast_2d;
                fast_2d.gale_deriv_scale =
                    if use_coarse || (self.vrs && self.vrs_uv_slots.is_some()) {
                        0.5
                    } else {
                        1.0
                    };
                if kernel.eval_color_fast(
                    fs_in.as_slice(),
                    ctx.fs_uniforms,
                    samplers,
                    &fast_2d,
                    mask16(cov),
                    &mut outs[..],
                    tape_regs,
                ) {
                    #[cfg(test)]
                    {
                        self.native_evals += 1;
                    }
                    return;
                }
            }
        }
        let _ = self.exec(cov, front);
    }

    /// Runs the fragment stage for the queued quads and returns the surviving lanes.
    pub(super) fn exec(&mut self, cov: u32, front: bool) -> Lane16 {
        let ctx = self.ctx;
        // A coarse VRS batch packs 4x4 super-quad centres, so implicit LOD needs the -1 bias
        // and an explicit derivative must halve its two-pixel lane difference.
        let use_grad = self.vrs && self.vrs_uv_slots.is_some();
        let use_coarse = self.vrs && self.vrs_coarse;
        self.vm.set_deriv_scale(if use_coarse { 0.5 } else { 1.0 });
        let mask = ctx.builtin_mask;
        if mask != 0 {
            if mask & (1 << builtin_id::FRAG_COORD_X) != 0 {
                self.batch.builtins.frag_coord_x = Lane16(self.batch.frag_x);
            }
            if mask & (1 << builtin_id::FRAG_COORD_Y) != 0 {
                self.batch.builtins.frag_coord_y = Lane16(self.batch.frag_y);
            }
            if mask & (1 << builtin_id::FRAG_COORD_Z) != 0 {
                self.batch.builtins.frag_coord_z = Lane16(self.batch.depth);
            }
            if mask & (1 << builtin_id::FRAG_COORD_W) != 0 {
                self.batch.builtins.frag_coord_w = Lane16(self.batch.inv_w);
            }
            if mask & (1 << builtin_id::FRONT_FACING) != 0 {
                self.batch.builtins.front_facing = if front {
                    Lane16::all_ones()
                } else {
                    Lane16::zero()
                };
            }
            // Point coords stay zero unless `draw_points` filled the quad slots.
            if mask & (1 << builtin_id::POINT_COORD_X) != 0 {
                self.batch.builtins.point_coord_x = Lane16(self.batch.pc_x);
            }
            if mask & (1 << builtin_id::POINT_COORD_Y) != 0 {
                self.batch.builtins.point_coord_y = Lane16(self.batch.pc_y);
            }
        }
        let Batch {
            fs_in,
            outs,
            builtins,
            zero_builtins,
            vrs_du_dx,
            vrs_du_dy,
            vrs_dv_dx,
            vrs_dv_dy,
            ..
        } = &mut *self.batch;
        let grad = if use_grad {
            Some(Grad2DLodSampler::new(
                ctx.samplers,
                vrs_du_dx,
                vrs_du_dy,
                vrs_dv_dx,
                vrs_dv_dy,
            ))
        } else {
            None
        };
        let coarse = use_coarse.then(|| CoarseLodSampler::new(ctx.samplers));
        let samplers: &dyn TextureSampler = match (&grad, &coarse) {
            (Some(grad), _) => grad,
            (None, Some(coarse)) => coarse,
            (None, None) => ctx.samplers,
        };
        if !self.vm_ready {
            self.vm
                .init_draw(&ctx.program.fs, ctx.fs_uniforms, samplers);
            self.vm_ready = true;
        }
        // A shader with no builtin load never reads the table, so the cached zero copy is free.
        let table: &FragmentBuiltins = if mask != 0 { builtins } else { zero_builtins };
        let alive = self.vm.exec_fragment(
            &ctx.program.fs,
            ctx.fs_uniforms,
            samplers,
            table,
            fs_in.as_slice(),
            mask16(cov),
            &mut outs[..],
        );
        if let Some(thresh) = ctx.state.alpha_to_coverage_threshold {
            return alive.and(outs[0][3].ge(Lane16::splat_f32(thresh)));
        }
        alive
    }

    /// Clears the queued quads while keeping the reusable batch buffers.
    #[inline(always)]
    pub(super) fn reset_batch(&mut self) {
        self.batch.quads = 0;
        self.batch.vrs_quads = 0;
        self.batch.vrs_rows = 0;
        self.batch.rows = 0;
        self.batch.vrs_stage_start = 0;
        self.batch.vrs_stage_len = 0;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        self.batch.multi_tri = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{CompareFunc, DepthState};

    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS: &str = r#"
precision highp float;
void main() { gl_FragColor = vec4(0.25, 0.5, 0.75, 1.0); }
"#;

    fn vrs_flush(quads: &[(i32, i32)], blend_fast: BlendFastKind, z_value: f32) -> TileCache {
        let prog = compile_and_link(VS, FS, GlApi::WebGl1, &[]).expect("program links");
        let tile = Rect {
            x: 0,
            y: 0,
            w: 32,
            h: 32,
        };
        let st = DrawState {
            viewport: tile,
            depth: DepthState {
                test_enabled: true,
                write_mask: true,
                func: CompareFunc::Less,
                ..DepthState::default()
            },
            ..DrawState::default()
        };
        let mut t = RenderTarget::new(32, 32, true, true).expect("render target");
        let mut cache = TileCache {
            color: [[10, 20, 30, 40]; TILE_PIXELS],
            loaded_color: u32::MAX,
            hiz_valid: true,
            hiz_max: [1.0; 16],
            ..TileCache::default()
        };
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile_ref = tile;
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: &prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: tile,
            height: 32.0,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: false,
            fast_color: None,
            fast_rgba: None,
            fast_packed: None,
            color_outputs: 1,
            writes_color: true,
            has_depth: true,
            has_stencil: false,
            cache: CachePlan {
                color: true,
                depth_load: true,
                depth_store: true,
                stencil_load: false,
                stencil_store: false,
            },
            builtin_mask: 0,
            needs_depth: true,
            has_pixel_test: true,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: true,
        });
        let tri = PreparedTri {
            pos: [[0.0, 0.0], [8.0, 0.0], [0.0, 8.0]],
            z: [z_value; 3],
            inv_w: [1.0; 3],
            inv_area: 0.25,
            depth_bias: 0.0,
            min: [0, 0],
            max: [32, 32],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base: 0,
        };
        {
            let mut raster = Raster::new(
                &mut ctx,
                &[],
                &[],
                &mut batch,
                &mut t,
                Some(&mut cache),
                &mut vm,
                None,
                &mut hiz,
                &mut consts,
                &mut tile_ref,
            );
            raster.vrs = true;
            raster.vrs_coarse = false;
            raster.blend_fast = blend_fast;
            raster.hiz_track = true;
            raster.flush_write_depth = true;
            let w1 = Lane4::from_f32s(0.1, 0.2, 0.3, 0.4);
            let w2 = Lane4::from_f32s(0.4, 0.3, 0.2, 0.1);
            let z = Lane4::splat_f32(z_value);
            for &(qx, qy) in quads {
                raster.push_vrs_quad(&tri, qx, qy, 0xF, 0xF, w1, w2, z, &[]);
            }
            if quads.len() < VRS_QUADS {
                raster.finish_staged_vrs(&tri);
                raster.flush_vrs();
            }
        }
        cache
    }

    #[test]
    fn merge_hiz_written_matches_scalar_min() {
        let mut written = [0u64; 16];
        let mut z = [0.0f32; 16];
        let mut max = [0.0f32; 16];
        let values = [0.0, -0.0, 0.125, 0.5, -0.25, f32::NAN, f32::INFINITY, 1.0];
        for b in 0..16 {
            written[b] = if b % 3 == 0 { u64::MAX } else { b as u64 };
            z[b] = values[b % values.len()];
            max[b] = values[(b + 3) % values.len()];
        }
        let mut cache = TileCache {
            hiz_max: max,
            ..TileCache::default()
        };
        let mut expected = max;
        for b in 0..16 {
            if written[b] == u64::MAX {
                expected[b] = max[b].min(z[b]);
            }
        }
        merge_hiz_written(&mut cache, &written, &z);
        for (b, &want) in expected.iter().enumerate() {
            assert_eq!(cache.hiz_max[b].to_bits(), want.to_bits(), "block {b}");
        }
    }

    #[test]
    fn flush_vrs_partial_and_blend_keep_depth_and_color_parity() {
        let expected = pack_u8x4([0.25, 0.5, 0.75, 1.0]);
        let quads = [(0, 0), (2, 0), (4, 0)];
        for blend in [
            BlendFastKind::None,
            BlendFastKind::SrcAlpha { alpha_one: false },
        ] {
            let cache = vrs_flush(&quads, blend, 0.25);
            assert_eq!(cache.color[0], expected, "blend {blend:?}");
            assert_eq!(cache.depth[0], 0.25, "blend {blend:?}");
            assert_eq!(cache.dirty_color, 0b11, "blend {blend:?}");
            assert_eq!(cache.dirty_depth, 0b11, "blend {blend:?}");
            assert_eq!(cache.hiz_max[0], 1.0, "blend {blend:?}");
        }
    }

    #[test]
    fn flush_vrs_full_block_tightens_hiz_bound() {
        let expected = pack_u8x4([0.25, 0.5, 0.75, 1.0]);
        let mut quads = Vec::new();
        for qy in [0, 2, 4, 6] {
            for qx in [0, 2, 4, 6] {
                quads.push((qx, qy));
            }
        }
        let cache = vrs_flush(&quads, BlendFastKind::None, 0.25);
        assert_eq!(quads.len(), VRS_QUADS);
        assert_eq!(cache.color[0], expected);
        assert_eq!(cache.depth[0], 0.25);
        assert_eq!(cache.dirty_color, 0xFF);
        assert_eq!(cache.dirty_depth, 0xFF);
        assert_eq!(cache.hiz_max[0], 0.25);
        assert_eq!(cache.hiz_max[1], 1.0);
        assert_eq!(cache.color[8 * TILE_STRIDE + 8], [10, 20, 30, 40]);
    }
}
