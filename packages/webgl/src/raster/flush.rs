// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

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
        self.zless.sink = self.zless.sink.wrapping_add(1);
        let pending = self.batch.quads;
        if pending == 0 {
            self.batch.multi_tri = false;
            return;
        }
        let cov = self.batch.cov;
        let early = self.batch.early_ok;
        let front = self.batch.front;
        // A depth-only kernel writes the early-Z depth and no color at all.
        let depth_only = matches!(self.native_kernel, Some(NativeFragKernel::DepthOnly));
        if depth_only {
            cold_flush_native_depth(self, cov, early, front);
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

    /// Runs the fragment stage for the queued quads and returns the surviving lanes.
    pub(super) fn exec(&mut self, cov: u32, front: bool) -> Lane16 {
        let ctx = self.ctx;
        self.vm.set_deriv_scale(1.0);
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
            ..
        } = &mut *self.batch;
        let samplers: &dyn TextureSampler = ctx.samplers;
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
        self.batch.rows = 0;
        self.batch.cov = 0;
        self.batch.early_ok = 0;
        self.batch.multi_tri = false;
    }
}
