// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-wide (4 x 2x2 quad) SIMD128 shader VM for vertex and fragment execution. Each register
//! holds 16 lanes as four `Lane4` quads; comparisons produce lane masks used by `select`, the
//! mask stack and masked writes, and blocks with no active lane are skipped. Every index and
//! jump target is verified by `optimize_and_verify`, so the interpreter uses saturating reads.

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{builtin_id, CompiledShader, TextureSampler, MASK_STACK_DEPTH};

/// Per-vertex builtins (`gl_VertexID`, `gl_InstanceID`) for `Op::LoadBuiltin`.
#[derive(Clone, Copy, Debug)]
pub struct VertexBuiltins {
    pub vertex_id: Lane16,
    pub instance_id: Lane16,
}

/// Per-fragment builtins for `Op::LoadBuiltin`.
#[derive(Clone, Copy, Debug)]
pub struct FragmentBuiltins {
    pub frag_coord_x: Lane16,
    pub frag_coord_y: Lane16,
    pub frag_coord_z: Lane16,
    pub frag_coord_w: Lane16,
    pub front_facing: Lane16,
    pub point_coord_x: Lane16,
    pub point_coord_y: Lane16,
}

/// Builtin id table size (`builtin_id::INSTANCE_ID + 1`).
const BUILTIN_SLOTS: usize = 9;

/// Register slots covered by the fixed fast path (`FastRegs`): 256 x 64 B = 16 KiB.
pub(crate) const FAST_REG_CAP: usize = 256;

/// Back-jump budget per `run` call, so a malformed loop cannot hang the VM.
const MAX_BACK_JUMPS: u32 = 4096;

/// `ArgDot3` `score` operand meaning "seed from `base` and scan `1..count`".
const SELF_SEED_SCORE: u16 = u16::MAX;

/// Rotation applied to loop-carried dot3 accumulator halves. It keeps the state as two i64
/// locals across the loop back edge, so TurboFan keeps it in GPRs instead of a v128 that would
/// be spilled by the loop's stack check.
const BEST_HALF_ROT: u32 = 13;

pub(crate) mod fast_op;

use fast_op::FastOp;

/// Expands `body` once per quad with `q` a constant index, so lane fields stay in registers.
macro_rules! for_quads {
    ($q:ident, $body:block) => {{
        {
            let $q = 0usize;
            $body
        }
        {
            let $q = 1usize;
            $body
        }
        {
            let $q = 2usize;
            $body
        }
        {
            let $q = 3usize;
            $body
        }
    }};
}

mod control;
mod dot3;
mod interp;
mod sample;
mod scalar;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(crate) use scalar::{positive_exponent, pow_exp2_4quads_in_place, pow_log2_4quads_in_place};
pub(crate) use scalar::uniform_positive_lane16;
mod util;
mod vector;
#[cfg(test)]
mod tests;

use control::{
    cross3_lanes, exec_discard, exec_divergent_return, exec_rare_math, exec_slow_op,
    merge_frag_return, reflect3_lanes, scale_deriv, smoothstep_lanes,
};
use dot3::{exec_arg_dot3_general, exec_reduce_dot3};
use interp::run;
#[cfg(test)]
use interp::{run_impl, run_slow};
use sample::{exec_sample, exec_sample_lod_fast, exec_texel_fetch_fast, merge_sampled_window};
use scalar::{
    bit_bin_lanes, exec_binary_transcendental, exec_sincos, exec_unary_cos, exec_unary_sin,
    exec_unary_transcendental,
};
use util::{activate, index_clamp, mask_from_nonzero, push_depth, st, st_set};
use vector::{exec_vec_op, exec_vec_un_math};

const _: () = assert!(MASK_STACK_DEPTH.is_power_of_two());

/// One run of bytecode, shared by both stages.
struct Ctx<'a> {
    uniforms: &'a [f32],
    samplers: &'a dyn TextureSampler,
    builtins: &'a [Lane16],
    inputs: &'a [Lane16],
    /// Bit patterns `Op::LoadConst` rematerializes; empty unless the shader overflowed.
    const_pool: &'a [u32],
    fragment: bool,
    /// Multiplier on `dFdx`/`dFdy`/`fwidth`: `1.0` on 1-pixel lane spacing, `0.5` on the
    /// `4x4` super-quad packing whose adjacent lanes sit two pixels apart.
    deriv_scale: f32,
}

/// Stage outputs, at most one of which is present.
struct Outs<'a> {
    vert: Option<&'a mut [Lane16]>,
    /// Fragment outputs: `MAX_MRT_OUTPUTS` color vec4s followed by the depth vec4 at index 4.
    frag: Option<&'a mut [[Lane16; 4]]>,
}

/// The mask stack plus the live/early-exit lane state. All of it lives on `ShaderVm` so the
/// interpreter loop keeps no address-taken `Lane16` local (64 bytes of shadow stack each); the
/// exit helpers initialize `retired`/`discarded` on the first exit of a run, and `all_alive`
/// guards every other read.
struct LaneMasks {
    stack: [Lane16; MASK_STACK_DEPTH],
    /// Live-lane mask of the packed interpreter's current batch.
    active: Lane16,
    retired: Lane16,
    discarded: Lane16,
}

impl LaneMasks {
    /// An empty mask stack with no live, retired or discarded lanes. Every read happens after
    /// slot 0 is installed and after each push writes its slot, so zero slots are never observed.
    fn new() -> Self {
        Self {
            stack: [Lane16::zero(); MASK_STACK_DEPTH],
            active: Lane16::zero(),
            retired: Lane16::zero(),
            discarded: Lane16::zero(),
        }
    }
}

#[inline(always)]
fn rd(regs: &[Lane16], i: u16) -> Lane16 {
    match regs.get(usize::from(i)) {
        Some(v) => *v,
        None => Lane16::zero(),
    }
}

#[inline(always)]
fn wr(regs: &mut [Lane16], i: u16, v: Lane16) {
    if let Some(slot) = regs.get_mut(i as usize) {
        *slot = v;
    }
}

/// Register access shared by the fixed fast path and the variable-length fallback. `get_q4` and
/// `set_q4` touch one 16-byte quad, so a per-quad op never copies the whole 64-byte `Lane16`.
trait RegFile {
    fn rd(&self, i: u16) -> Lane16;
    fn wr(&mut self, i: u16, v: Lane16);
    fn get_q4(&self, i: u16, q: u8) -> Lane4;
    fn set_q4(&mut self, i: u16, q: u8, v: Lane4);
    fn as_mut_slice(&mut self) -> &mut [Lane16];
}

/// Fixed 256-slot view: `i as u8` is provably below `FAST_REG_CAP`, so indexing needs no check.
struct FastRegs<'a>(&'a mut [Lane16; FAST_REG_CAP]);

impl FastRegs<'_> {
    /// The slot of a packed register operand. The operand is already one byte, so the address
    /// `regs + (reg << 6)` is computed once per operand instead of once per quad of a `Lane16`.
    #[inline(always)]
    fn slot(&self, r: u8) -> &Lane16 {
        &self.0[usize::from(r)]
    }

    #[inline(always)]
    fn slot_mut(&mut self, r: u8) -> &mut Lane16 {
        &mut self.0[usize::from(r)]
    }
}

impl RegFile for FastRegs<'_> {
    #[inline(always)]
    fn rd(&self, i: u16) -> Lane16 {
        self.0[usize::from(i as u8)]
    }

    #[inline(always)]
    fn wr(&mut self, i: u16, v: Lane16) {
        self.0[usize::from(i as u8)] = v;
    }

    #[inline(always)]
    fn get_q4(&self, i: u16, q: u8) -> Lane4 {
        self.0[usize::from(i as u8)].0[usize::from(q & 3)]
    }

    #[inline(always)]
    fn set_q4(&mut self, i: u16, q: u8, v: Lane4) {
        self.0[usize::from(i as u8)].0[usize::from(q & 3)] = v;
    }

    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [Lane16] {
        self.0
    }
}

/// Variable-length view that keeps the saturating accessors for `num_regs > FAST_REG_CAP`.
struct SliceRegs<'a>(&'a mut [Lane16]);

impl RegFile for SliceRegs<'_> {
    #[inline(always)]
    fn rd(&self, i: u16) -> Lane16 {
        match self.0.get(usize::from(i)) {
            Some(v) => *v,
            None => Lane16::zero(),
        }
    }

    #[inline(always)]
    fn wr(&mut self, i: u16, v: Lane16) {
        if let Some(slot) = self.0.get_mut(i as usize) {
            *slot = v;
        }
    }

    #[inline(always)]
    fn get_q4(&self, i: u16, q: u8) -> Lane4 {
        self.0
            .get(i as usize)
            .map_or_else(Lane4::zero, |v| v.0[usize::from(q & 3)])
    }

    #[inline(always)]
    fn set_q4(&mut self, i: u16, q: u8, v: Lane4) {
        if let Some(slot) = self.0.get_mut(i as usize) {
            slot.0[usize::from(q & 3)] = v;
        }
    }

    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [Lane16] {
        self.0
    }
}

/// 16-wide SIMD128 shader interpreter with a per-draw register file and mask stack.
pub struct ShaderVm {
    regs: Vec<Lane16>,
    /// Mask stack and early-exit state; only slot 0 of the stack is reset per call.
    masks: LaneMasks,
    /// Compact 8-byte form of the current shader's `ops`, rebuilt in `init_draw`.
    fast_ops: Vec<FastOp>,
    /// `CompiledShader::id` of the shader `fast_ops` was compiled from (`None` when unkeyed).
    fast_key: Option<u64>,
    /// True when `fast_ops` holds a complete, usable encoding of the current `ops`.
    fast_ok: bool,
    /// Multiplier applied to `dFdx`/`dFdy`/`fwidth`; see `Ctx::deriv_scale`.
    deriv_scale: f32,
    /// Reusable per-stage builtin table, so no batch builds a 576 B table on the stack.
    builtins: [Lane16; BUILTIN_SLOTS],
    /// All-ones lane mask passed as a batch's initial mask without a stack temporary.
    all_ones: Lane16,
}

impl ShaderVm {
    pub fn new() -> Self {
        Self {
            regs: vec![Lane16::zero(); FAST_REG_CAP],
            masks: LaneMasks::new(),
            fast_ops: Vec::new(),
            fast_key: None,
            fast_ok: false,
            deriv_scale: 1.0,
            builtins: [Lane16::zero(); BUILTIN_SLOTS],
            all_ones: Lane16::all_ones(),
        }
    }

    /// Scales `dFdx`/`dFdy`/`fwidth` for the packing the next run shades: `0.5` while
    /// adjacent lanes are two pixels apart, `1.0` on the per-pixel and tight packings.
    #[inline(always)]
    pub fn set_deriv_scale(&mut self, scale: f32) {
        self.deriv_scale = scale;
    }

    /// Rebuilds `fast_ops` when the shader's op stream changed since the last call.
    #[cold]
    #[inline(never)]
    fn sync_fast(&mut self, shader: &CompiledShader) {
        // Key on the optimizer's monotonic id, never a `Vec` pointer: a deleted program's
        // allocation can be reused at the same address and length by an unrelated shader.
        if shader.id != 0 {
            if self.fast_key == Some(shader.id) {
                return;
            }
            self.fast_key = Some(shader.id);
        } else {
            // A hand-built shader carries no identity, so it is never cached.
            self.fast_key = None;
        }
        // Cache the miss too: a shader too large for the packed form keeps the wide interpreter
        // without recompiling on every batch.
        self.fast_ok =
            shader.num_regs <= FAST_REG_CAP && fast_op::compile(&shader.ops, &mut self.fast_ops);
    }

    /// Grows to `n` slots, zeroing only new ones: a redraw never clears the register file.
    #[inline(always)]
    fn ensure_regs(&mut self, n: usize) {
        if self.regs.len() < n {
            self.grow_regs(n);
        }
    }

    /// Outlined register-file growth; only shaders past `FAST_REG_CAP` reach it after startup.
    #[cold]
    #[inline(never)]
    fn grow_regs(&mut self, n: usize) {
        self.regs.resize(n, Lane16::zero());
    }

    /// Loads constants and uniforms and runs the hoisted `setup_ops` once per draw.
    pub fn init_draw(
        &mut self,
        shader: &CompiledShader,
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
    ) {
        self.ensure_regs(FAST_REG_CAP.max(shader.num_regs));
        for &(r, value) in &shader.const_inits {
            wr(&mut self.regs, r, Lane16::splat_f32(value));
        }
        for &(r, idx) in &shader.uniform_inits {
            let value = uniforms.get(idx as usize).copied().unwrap_or(0.0);
            wr(&mut self.regs, r, Lane16::splat_f32(value));
        }
        // A compacted shader already owns its packed stream, so only a raw one needs the cache.
        if shader.fast_ops.is_none() {
            self.sync_fast(shader);
        }
        if shader.setup_ops.is_empty() {
            return;
        }
        let ctx = Ctx {
            uniforms,
            samplers,
            builtins: &[],
            inputs: &[],
            const_pool: &shader.const_pool,
            fragment: false,
            deriv_scale: 1.0,
        };
        let mut outs = Outs {
            vert: None,
            frag: None,
        };
        run(
            &mut self.regs,
            shader.num_regs,
            &mut self.masks,
            None,
            &ctx,
            &mut outs,
            &shader.setup_ops,
            self.all_ones,
        );
    }

    /// Executes one batch of 16 vertices.
    pub fn exec_vertex(
        &mut self,
        shader: &CompiledShader,
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        builtins: &VertexBuiltins,
        inputs: &[Lane16],
        outputs: &mut [Lane16],
    ) {
        let num_regs = shader.num_regs;
        if num_regs > FAST_REG_CAP {
            self.ensure_regs(num_regs);
        }
        // A compacted shader runs its own packed stream; a raw one rebuilds the VM cache.
        let fast = match shader.fast_ops.as_deref() {
            Some(fast) => Some(fast),
            None => {
                if shader.id == 0 || self.fast_key != Some(shader.id) {
                    self.sync_fast(shader);
                }
                if self.fast_ok {
                    Some(self.fast_ops.as_slice())
                } else {
                    None
                }
            }
        };
        outputs.fill(Lane16::zero());
        let mut outs = Outs {
            vert: Some(outputs),
            frag: None,
        };
        // A stage that loads no builtin skips the table, so `Op::LoadBuiltin` would read zero;
        // `optimize_and_verify` sets `builtin_mask` from every load the program really has.
        let mask = shader.reflection.builtin_mask;
        let table: &[Lane16] = if mask == 0 {
            &[]
        } else {
            fill_vertex_builtins(&mut self.builtins, mask, builtins);
            &self.builtins
        };
        let ctx = Ctx {
            uniforms,
            samplers,
            builtins: table,
            inputs,
            const_pool: &shader.const_pool,
            fragment: false,
            deriv_scale: 1.0,
        };
        run(
            &mut self.regs,
            num_regs,
            &mut self.masks,
            fast,
            &ctx,
            &mut outs,
            &shader.ops,
            self.all_ones,
        );
    }

    /// Executes 16 fragments (4 x 2x2 quads) and returns the lanes that survived.
    #[allow(clippy::too_many_arguments)]
    pub fn exec_fragment(
        &mut self,
        shader: &CompiledShader,
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        builtins: &FragmentBuiltins,
        inputs: &[Lane16],
        active_mask: Lane16,
        outputs: &mut [[Lane16; 4]],
    ) -> Lane16 {
        let num_regs = shader.num_regs;
        if num_regs > FAST_REG_CAP {
            self.ensure_regs(num_regs);
        }
        // A compacted shader runs its own packed stream; a raw one rebuilds the VM cache.
        let fast = match shader.fast_ops.as_deref() {
            Some(fast) => Some(fast),
            None => {
                if shader.id == 0 || self.fast_key != Some(shader.id) {
                    self.sync_fast(shader);
                }
                if self.fast_ok {
                    Some(self.fast_ops.as_slice())
                } else {
                    None
                }
            }
        };
        let mut outs = Outs {
            vert: None,
            frag: Some(outputs),
        };
        // See `exec_vertex`: a stage with no builtin load never builds the per-lane table.
        let mask = shader.reflection.builtin_mask;
        let table: &[Lane16] = if mask == 0 {
            &[]
        } else {
            fill_fragment_builtins(&mut self.builtins, mask, builtins);
            &self.builtins
        };
        let ctx = Ctx {
            uniforms,
            samplers,
            builtins: table,
            inputs,
            const_pool: &shader.const_pool,
            fragment: true,
            deriv_scale: self.deriv_scale,
        };
        run(
            &mut self.regs,
            num_regs,
            &mut self.masks,
            fast,
            &ctx,
            &mut outs,
            &shader.ops,
            active_mask,
        )
    }
}

/// Copies only the fragment builtin slots `mask` says the stage loads. Unset slots are never
/// read because the VM trusts `builtin_mask`; vertex-only slots loaded by a hand-built shader
/// stay zero.
#[inline(always)]
fn fill_fragment_builtins(table: &mut [Lane16; BUILTIN_SLOTS], mask: u16, b: &FragmentBuiltins) {
    if mask & (1u16 << builtin_id::FRAG_COORD_X) != 0 {
        table[usize::from(builtin_id::FRAG_COORD_X)] = b.frag_coord_x;
    }
    if mask & (1u16 << builtin_id::FRAG_COORD_Y) != 0 {
        table[usize::from(builtin_id::FRAG_COORD_Y)] = b.frag_coord_y;
    }
    if mask & (1u16 << builtin_id::FRAG_COORD_Z) != 0 {
        table[usize::from(builtin_id::FRAG_COORD_Z)] = b.frag_coord_z;
    }
    if mask & (1u16 << builtin_id::FRAG_COORD_W) != 0 {
        table[usize::from(builtin_id::FRAG_COORD_W)] = b.frag_coord_w;
    }
    if mask & (1u16 << builtin_id::FRONT_FACING) != 0 {
        table[usize::from(builtin_id::FRONT_FACING)] = b.front_facing;
    }
    if mask & (1u16 << builtin_id::POINT_COORD_X) != 0 {
        table[usize::from(builtin_id::POINT_COORD_X)] = b.point_coord_x;
    }
    if mask & (1u16 << builtin_id::POINT_COORD_Y) != 0 {
        table[usize::from(builtin_id::POINT_COORD_Y)] = b.point_coord_y;
    }
    if mask & (1u16 << builtin_id::VERTEX_ID) != 0 {
        table[usize::from(builtin_id::VERTEX_ID)] = Lane16::zero();
    }
    if mask & (1u16 << builtin_id::INSTANCE_ID) != 0 {
        table[usize::from(builtin_id::INSTANCE_ID)] = Lane16::zero();
    }
}

/// Copies only the vertex builtin slots `mask` says the stage loads; fragment-only slots loaded
/// by a hand-built shader stay zero.
#[inline(always)]
fn fill_vertex_builtins(table: &mut [Lane16; BUILTIN_SLOTS], mask: u16, b: &VertexBuiltins) {
    if mask & (1u16 << builtin_id::VERTEX_ID) != 0 {
        table[usize::from(builtin_id::VERTEX_ID)] = b.vertex_id;
    }
    if mask & (1u16 << builtin_id::INSTANCE_ID) != 0 {
        table[usize::from(builtin_id::INSTANCE_ID)] = b.instance_id;
    }
    const FRAG_MASK: u16 = (1u16 << builtin_id::FRAG_COORD_X)
        | (1u16 << builtin_id::FRAG_COORD_Y)
        | (1u16 << builtin_id::FRAG_COORD_Z)
        | (1u16 << builtin_id::FRAG_COORD_W)
        | (1u16 << builtin_id::FRONT_FACING)
        | (1u16 << builtin_id::POINT_COORD_X)
        | (1u16 << builtin_id::POINT_COORD_Y);
    if mask & FRAG_MASK != 0 {
        for id in [
            builtin_id::FRAG_COORD_X,
            builtin_id::FRAG_COORD_Y,
            builtin_id::FRAG_COORD_Z,
            builtin_id::FRAG_COORD_W,
            builtin_id::FRONT_FACING,
            builtin_id::POINT_COORD_X,
            builtin_id::POINT_COORD_Y,
        ] {
            if mask & (1u16 << id) != 0 {
                table[usize::from(id)] = Lane16::zero();
            }
        }
    }
}

impl Default for ShaderVm {
    fn default() -> Self {
        Self::new()
    }
}
