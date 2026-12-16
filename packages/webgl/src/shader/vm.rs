// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-wide (4 x 2x2 quad) SIMD128 shader VM for vertex and fragment execution. Each register
//! holds 16 lanes as four `Lane4` quads; comparisons produce lane masks used by `select`, the
//! mask stack and masked writes, and blocks with no active lane are skipped. Every index and
//! jump target is verified by `optimize_and_verify`, so the interpreter uses saturating reads.

use crate::math::{Lane16, Lane4};
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::trunc_i32_bounded_v128;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_abs, f32x4_convert_i32x4, f32x4_ge, f32x4_lt, f32x4_mul, f32x4_splat, f32x4_sub,
    f32x4_trunc, i8x16_bitmask, i32x4, i32x4_eq, i32x4_extract_lane, i32x4_shl, i32x4_shr,
    i32x4_shuffle, i32x4_splat, i32x4_sub, u32x4_shr, v128, v128_and, v128_or, v128_xor,
};
use crate::shader::ir::{
    builtin_id, BitCast, BitUnOp, CmpOp, CompiledShader, Op, TextureSampler, VecBinOp, VecUnOp,
    MAX_OUTS, MASK_STACK_DEPTH,
};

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

/// Picks a register window from the read-only halves around a mutable destination window.
fn pick_side<'a>(
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst_start: usize,
    dst_len: usize,
    start: usize,
    len: usize,
) -> Option<&'a [Lane16]> {
    let end = start.checked_add(len)?;
    let dst_end = dst_start + dst_len;
    if end <= dst_start {
        head.get(start..end)
    } else if start >= dst_end {
        let rel = start - dst_end;
        tail.get(rel..rel + len)
    } else {
        None
    }
}

/// A destination register window split out of the file, with the read-only head and tail that
/// source windows can be picked from without a per-element bounds check.
struct DstSplit<'a> {
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst_start: usize,
    dst: &'a mut [Lane16],
}

impl<'a> DstSplit<'a> {
    fn new(regs: &'a mut [Lane16], dst: u16, count: usize) -> Option<Self> {
        let dst_start = usize::from(dst);
        let dst_end = dst_start.checked_add(count)?;
        if dst_end > regs.len() || dst_end > 0x1_0000 {
            return None;
        }
        let (head, rest) = regs.split_at_mut(dst_start);
        let head: &'a [Lane16] = head;
        let (dst, tail) = rest.split_at_mut(count);
        Some(Self {
            head,
            tail,
            dst_start,
            dst,
        })
    }

    fn pick(&self, start: usize, len: usize) -> Option<&'a [Lane16]> {
        if start.checked_add(len)? > 0x1_0000 {
            return None;
        }
        pick_side(
            self.head,
            self.tail,
            self.dst_start,
            self.dst.len(),
            start,
            len,
        )
    }
}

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

#[inline(always)]
fn st(stack: &[Lane16; MASK_STACK_DEPTH], sp: usize) -> Lane16 {
    stack[sp & (MASK_STACK_DEPTH - 1)]
}

#[inline(always)]
fn st_set(stack: &mut [Lane16; MASK_STACK_DEPTH], sp: usize, v: Lane16) {
    stack[sp & (MASK_STACK_DEPTH - 1)] = v;
}

/// Saturates at the top slot; `verify` already rejects nesting that deep.
#[inline(always)]
fn push_depth(sp: &mut usize) {
    if *sp + 1 < MASK_STACK_DEPTH {
        *sp += 1;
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

/// GLSL `clamp(floor(v), 0, len - 1)` as a register offset index.
#[inline(always)]
fn index_clamp(v: f32, len: u16) -> usize {
    if len == 0 {
        return 0;
    }
    let hi = f32::from(len - 1);
    let k = v.floor().clamp(0.0, hi);
    k as usize
}

fn write_quad_active(regs: &mut [Lane16], dst: u16, q: usize, active: Lane4, out: [Lane4; 4]) {
    let Some(window) = regs
        .get_mut(usize::from(dst)..)
        .and_then(|r| r.get_mut(..4))
    else {
        return;
    };
    let Ok(window) = <&mut [Lane16; 4]>::try_from(window) else {
        return;
    };
    let q = q & 3;
    window[0].0[q] = Lane4::select(active, out[0], window[0].0[q]);
    window[1].0[q] = Lane4::select(active, out[1], window[1].0[q]);
    window[2].0[q] = Lane4::select(active, out[2], window[2].0[q]);
    window[3].0[q] = Lane4::select(active, out[3], window[3].0[q]);
}

/// Merges a sampled batch into `regs[dst..dst + 4]`, writing only active lanes so inactive
/// lanes keep their earlier values. Out-of-range windows are ignored.
fn merge_sampled_window(regs: &mut [Lane16], dst: usize, active: &Lane16, out: &[Lane16; 4]) {
    let Some(window) = regs.get_mut(dst..).and_then(|r| r.get_mut(..4)) else {
        return;
    };
    let Ok(window) = <&mut [Lane16; 4]>::try_from(window) else {
        return;
    };
    for_quads!(q, {
        let mask = active.0[q];
        window[0].0[q] = Lane4::select(mask, out[0].0[q], window[0].0[q]);
        window[1].0[q] = Lane4::select(mask, out[1].0[q], window[1].0[q]);
        window[2].0[q] = Lane4::select(mask, out[2].0[q], window[2].0[q]);
        window[3].0[q] = Lane4::select(mask, out[3].0[q], window[3].0[q]);
    });
}

fn write_batch_ref(regs: &mut [Lane16], dst: u16, active: &Lane16, out: &[Lane16; 4]) {
    merge_sampled_window(regs, usize::from(dst), active, out);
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

/// Matches `math::TRIG_FAST_LIMIT`: angles past this bound take the exact scalar path.
const TRIG_FAST_LIMIT: f32 = 65_536.0;

/// Every lane inside the fast trig range, matching `math::trig_fast_v128`.
#[inline(always)]
fn trig_fast_lane4(x: Lane4) -> bool {
    x.abs().le(Lane4::splat_f32(TRIG_FAST_LIMIT)).mask_all()
}

/// Exact `sin` of a quad outside the fast trig range, matching `math::sin_cos_exact_v128`'s sin
/// half bit for bit. The input crosses as GPR halves and the call returns in xmm1, so no vector
/// is live across the libm calls.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn sin_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).sin()
}

/// Exact `cos` of a quad outside the fast trig range, matching `math::sin_cos_exact_v128`'s cos
/// half bit for bit.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn cos_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).cos()
}

/// Scalar libm wrappers for the exact `tan` path; each crosses in GPRs so no vector register is
/// live across a call.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn sin_bits(x: u32) -> u32 {
    f32::from_bits(x).sin().to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn cos_bits(x: u32) -> u32 {
    f32::from_bits(x).cos().to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn div_bits(a: u32, b: u32) -> u32 {
    (f32::from_bits(a) / f32::from_bits(b)).to_bits()
}

#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn tan_bits(x: u32) -> u32 {
    div_bits(sin_bits(x), cos_bits(x))
}

/// Exact `tan` of a quad outside the fast trig range, matching `Lane4::tan`'s scalar fallback
/// lane for lane. The four results stay in GPR slots until the final vector is built.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn tan_exact_lane4(lo: u64, hi: u64) -> Lane4 {
    Lane4::from_bits([
        tan_bits(lo as u32),
        tan_bits((lo >> 32) as u32),
        tan_bits(hi as u32),
        tan_bits((hi >> 32) as u32),
    ])
}

/// `log` over one quad, outlined so the cold unary switch keeps no vector live across its frame.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn log_lane4(lo: u64, hi: u64) -> Lane4 {
    lane4_from_halves(lo, hi).log()
}

/// One unary transcendental over a single 2x2 quad, keyed by its packed opcode. Outlined and
/// shared by both register files so the cold switch does not hold a constant vector set per
/// monomorphization.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn un_lane(code: u32, lo: u64, hi: u64) -> Lane4 {
    match code as u8 {
        0 => lane4_from_halves(lo, hi).sin(),
        1 => lane4_from_halves(lo, hi).cos(),
        2 => lane4_from_halves(lo, hi).exp2(),
        3 => lane4_from_halves(lo, hi).log2(),
        4 => lane4_from_halves(lo, hi).asin(),
        5 => lane4_from_halves(lo, hi).acos(),
        6 => lane4_from_halves(lo, hi).tanh(),
        7 => {
            let x = lane4_from_halves(lo, hi);
            if trig_fast_lane4(x) {
                x.tan()
            } else {
                tan_exact_lane4(lo, hi)
            }
        }
        8 => lane4_from_halves(lo, hi).atan(),
        9 => lane4_from_halves(lo, hi).sinh(),
        10 => lane4_from_halves(lo, hi).cosh(),
        11 => lane4_from_halves(lo, hi).exp(),
        _ => log_lane4(lo, hi),
    }
}

/// Maps a unary transcendental `Op` to its packed opcode, destination, and source.
#[inline(always)]
fn unary_parts(op: Op) -> Option<(u8, u16, u16)> {
    match op {
        Op::Sin { dst, src } => Some((0, dst, src)),
        Op::Cos { dst, src } => Some((1, dst, src)),
        Op::Exp2 { dst, src } => Some((2, dst, src)),
        Op::Log2 { dst, src } => Some((3, dst, src)),
        Op::Asin { dst, src } => Some((4, dst, src)),
        Op::Acos { dst, src } => Some((5, dst, src)),
        Op::Tanh { dst, src } => Some((6, dst, src)),
        Op::Tan { dst, src } => Some((7, dst, src)),
        Op::Atan { dst, src } => Some((8, dst, src)),
        Op::Sinh { dst, src } => Some((9, dst, src)),
        Op::Cosh { dst, src } => Some((10, dst, src)),
        Op::Exp { dst, src } => Some((11, dst, src)),
        Op::Log { dst, src } => Some((12, dst, src)),
        _ => None,
    }
}

/// One hot unary transcendental over every live quad. Each op gets its own outlined body so
/// the opcode is dispatched once instead of once per quad, and the four quads run straight-line
/// with no loop or switch inside them.
macro_rules! unary_quads {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    regs.set_q4(dst, q as u8, v.$method());
                }
            });
        }
    };
}

/// True when every quad has at least one live lane, the per-quad condition the unary
/// transcendentals apply before computing a quad.
#[inline(always)]
fn all_quads_live(active: &Lane16) -> bool {
    active.0[0].mask_any()
        && active.0[1].mask_any()
        && active.0[2].mask_any()
        && active.0[3].mask_any()
}

/// `sin`/`cos` over every live quad. When all four quads have a live lane the four fast
/// polynomials run straight-line with one shared range check; partial masks keep the per-quad
/// path so dead quads retain their old lanes.
macro_rules! unary_trig_quads {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            if all_quads_live(active) {
                let x0 = regs.get_q4(src, 0);
                let x1 = regs.get_q4(src, 1);
                let x2 = regs.get_q4(src, 2);
                let x3 = regs.get_q4(src, 3);
                let fast = trig_fast_lane4(x0)
                    & trig_fast_lane4(x1)
                    & trig_fast_lane4(x2)
                    & trig_fast_lane4(x3);
                if fast {
                    regs.set_q4(dst, 0, x0.$method());
                    regs.set_q4(dst, 1, x1.$method());
                    regs.set_q4(dst, 2, x2.$method());
                    regs.set_q4(dst, 3, x3.$method());
                    return;
                }
            }
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    regs.set_q4(dst, q as u8, v.$method());
                }
            });
        }
    };
}

/// One quad of a transcendental with many constants, outlined so the four-quad loop does not
/// hold its constant vectors in one frame (which spilled 13 vectors on x86-64 TurboFan).
macro_rules! quad_op {
    ($name:ident, $method:ident) => {
        #[inline(never)]
        fn $name<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4) {
            regs.set_q4(dst, q, a.$method());
        }
    };
}

quad_op!(log2_quad, log2);
quad_op!(log_quad, log);

/// A hot unary transcendental that calls one outlined per-quad helper.
macro_rules! unary_quads_split {
    ($name:ident, $helper:ident) => {
        #[inline(never)]
        fn $name<R: RegFile>(regs: &mut R, dst: u16, src: u16, active: &Lane16) {
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let v = regs.get_q4(src, q as u8);
                    $helper(regs, dst, q as u8, v);
                }
            });
        }
    };
}

unary_trig_quads!(exec_unary_sin, sin);
unary_trig_quads!(exec_unary_cos, cos);
unary_quads!(exec_unary_exp2, exp2);
unary_quads!(exec_unary_exp, exp);
unary_quads_split!(exec_unary_log2, log2_quad);
unary_quads_split!(exec_unary_log, log_quad);

/// Cold unary transcendentals share one switch per live quad; none is hot enough to deserve
/// its own outlined body.
#[cold]
#[inline(never)]
fn exec_unary_cold<R: RegFile>(regs: &mut R, code: u8, dst: u16, src: u16, active: &Lane16) {
    for q in 0..4u8 {
        if !active.0[usize::from(q)].mask_any() {
            continue;
        }
        let v = regs.get_q4(src, q);
        let (lo, hi) = lane4_halves(v);
        regs.set_q4(dst, q, un_lane(u32::from(code), lo, hi));
    }
}

/// The heavy unary transcendentals, outlined so the hot interpreter loop stays inside L1i.
/// The opcode match is hoisted out of the quad loop, and hot ops have their own small body.
#[inline(never)]
fn exec_unary_transcendental<R: RegFile>(
    regs: &mut R,
    code: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    match code {
        0 => exec_unary_sin(regs, dst, src, active),
        1 => exec_unary_cos(regs, dst, src, active),
        2 => exec_unary_exp2(regs, dst, src, active),
        3 => exec_unary_log2(regs, dst, src, active),
        11 => exec_unary_exp(regs, dst, src, active),
        12 => exec_unary_log(regs, dst, src, active),
        _ => exec_unary_cold(regs, code, dst, src, active),
    }
}

/// One quad of `SinCos`: the paired fast path in range and exact scalars outside it, written
/// straight into the two destination quads.
#[inline(never)]
fn sincos_quad<R: RegFile>(regs: &mut R, dst_sin: u16, dst_cos: u16, q: u8, a: Lane4) {
    if trig_fast_lane4(a) {
        let (s, c) = a.sin_cos();
        regs.set_q4(dst_sin, q, s);
        regs.set_q4(dst_cos, q, c);
    } else {
        let (lo, hi) = lane4_halves(a);
        let s = sin_exact_lane4(lo, hi);
        regs.set_q4(dst_sin, q, s);
        let c = cos_exact_lane4(lo, hi);
        regs.set_q4(dst_cos, q, c);
    }
}

/// `Sin` and `Cos` of one source, sharing a single argument reduction per live quad.
#[inline(never)]
fn exec_sincos<R: RegFile>(regs: &mut R, dst_sin: u16, dst_cos: u16, src: u16, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            let v = regs.get_q4(src, q as u8);
            sincos_quad(regs, dst_sin, dst_cos, q as u8, v);
        }
    });
}

/// One quad of `pow` or `atan2`, outlined so the four-quad loop does not hold either
/// transcendental's constant vectors in one frame (which spilled 13 vectors on x86-64).
/// The destination is written in place, so the call has no aggregate return slot.
#[inline(never)]
fn pow_quad<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4, b: Lane4) {
    regs.set_q4(dst, q, a.pow(b));
}

#[inline(never)]
fn atan2_quad<R: RegFile>(regs: &mut R, dst: u16, q: u8, a: Lane4, b: Lane4) {
    regs.set_q4(dst, q, a.atan2(b));
}

/// The heavy binary transcendentals, outlined for the same reason as the unary ones. The
/// `pow`/`atan2` choice is made once, outside the per-quad loop, and each live quad calls one
/// single-quad helper.
#[inline(never)]
fn exec_binary_transcendental<R: RegFile>(
    regs: &mut R,
    dst: u16,
    a: u16,
    b: u16,
    is_pow: bool,
    active: &Lane16,
) {
    macro_rules! quad_loop {
        ($f:ident) => {
            for_quads!(q, {
                if active.0[q].mask_any() {
                    let (av, bv) = (regs.get_q4(a, q as u8), regs.get_q4(b, q as u8));
                    $f(regs, dst, q as u8, av, bv);
                }
            });
        };
    }
    if is_pow {
        quad_loop!(pow_quad);
    } else {
        quad_loop!(atan2_quad);
    }
}

#[inline(always)]
fn indexed_offset(base: u16, stride: u8, len: u16, idx: f32) -> usize {
    base as usize + index_clamp(idx, len) * usize::from(stride)
}

#[inline(always)]
fn uniform_indexed(ctx: &Ctx<'_>, base: u16, stride: u8, len: u16, idx: f32) -> f32 {
    let off = indexed_offset(base, stride, len, idx);
    ctx.uniforms.get(off).copied().unwrap_or(0.0)
}

#[inline(always)]
fn reg_indexed(
    regs: &[Lane16],
    base: u16,
    stride: u8,
    len: u16,
    idx: f32,
    q: usize,
    k: usize,
) -> f32 {
    let off = indexed_offset(base, stride, len, idx);
    regs.get(off).map_or(0.0, |r| r.0[q].to_f32s()[k])
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn store_reg_lane(
    regs: &mut [Lane16],
    base: u16,
    stride: u8,
    len: u16,
    idx: f32,
    value: f32,
    mask: u32,
    q: usize,
    k: usize,
) {
    if mask == 0 {
        return;
    }
    let off = indexed_offset(base, stride, len, idx);
    if let Some(reg) = regs.get_mut(off) {
        let mut lanes = reg.0[q].to_f32s();
        lanes[k] = value;
        reg.0[q] = Lane4::from_f32s(lanes[0], lanes[1], lanes[2], lanes[3]);
    }
}

/// Dynamic uniform/register array access, which gathers per lane and is never hot.
#[cold]
#[inline(never)]
fn exec_indexed(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    match op {
        Op::LoadUniformIndexed {
            dst,
            base,
            idx,
            stride,
            len,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_f32s();
                let v = Lane4::from_f32s(
                    uniform_indexed(ctx, base, stride, len, idxs[0]),
                    uniform_indexed(ctx, base, stride, len, idxs[1]),
                    uniform_indexed(ctx, base, stride, len, idxs[2]),
                    uniform_indexed(ctx, base, stride, len, idxs[3]),
                );
                wr_lane4(regs, dst, q, v);
            });
        }
        Op::LoadRegIndexed {
            dst,
            base,
            idx,
            stride,
            len,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_f32s();
                let v = Lane4::from_f32s(
                    reg_indexed(regs, base, stride, len, idxs[0], q, 0),
                    reg_indexed(regs, base, stride, len, idxs[1], q, 1),
                    reg_indexed(regs, base, stride, len, idxs[2], q, 2),
                    reg_indexed(regs, base, stride, len, idxs[3], q, 3),
                );
                wr_lane4(regs, dst, q, v);
            });
        }
        Op::StoreRegIndexed {
            base,
            idx,
            stride,
            len,
            src,
        } => {
            for_quads!(q, {
                let idxs = rd_lane4(regs, idx, q).to_f32s();
                let values = rd_lane4(regs, src, q).to_f32s();
                let mask = active.0[q].to_bits();
                store_reg_lane(regs, base, stride, len, idxs[0], values[0], mask[0], q, 0);
                store_reg_lane(regs, base, stride, len, idxs[1], values[1], mask[1], q, 1);
                store_reg_lane(regs, base, stride, len, idxs[2], values[2], mask[2], q, 2);
                store_reg_lane(regs, base, stride, len, idxs[3], values[3], mask[3], q, 3);
            });
        }
        _ => {}
    }
}

/// Texture sampling, which crosses the `TextureSampler` contract and never belongs inline.
#[cold]
#[inline(never)]
fn exec_sample(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    match op {
        Op::Sample2D { dst, sampler, u, v } => {
            let (dst_i, u_i, v_i) = (usize::from(dst), usize::from(u), usize::from(v));
            if active.mask_all() {
                if let Some((u_ref, v_ref, _, out)) = sample_window3(regs, dst_i, u_i, v_i, u_i) {
                    ctx.samplers
                        .sample_2d_16(sampler, u_ref, v_ref, active, out);
                    return;
                }
            }
            for_quads!(q, {
                sample_2d_quad(regs, ctx, active, dst, u, v, sampler, q);
            });
        }
        Op::Sample2DLod {
            dst,
            sampler,
            u,
            v,
            lod,
        } => {
            let (dst_i, u_i, v_i, lod_i) = (
                usize::from(dst),
                usize::from(u),
                usize::from(v),
                usize::from(lod),
            );
            if active.mask_all() {
                if let Some((u_ref, v_ref, lod_ref, out)) =
                    sample_window3(regs, dst_i, u_i, v_i, lod_i)
                {
                    ctx.samplers
                        .sample_2d_lod_16(sampler, u_ref, v_ref, lod_ref, active, out);
                    return;
                }
            }
            for_quads!(q, {
                sample_lod_quad(regs, ctx, active, dst, u, v, lod, sampler, q);
            });
        }
        Op::TexelFetch2D {
            dst,
            sampler,
            x,
            y,
            lod,
        } => {
            let (dst_i, x_i, y_i, lod_i) = (
                usize::from(dst),
                usize::from(x),
                usize::from(y),
                usize::from(lod),
            );
            if active.mask_all() {
                if let Some((x_ref, y_ref, lod_ref, out)) =
                    sample_window3(regs, dst_i, x_i, y_i, lod_i)
                {
                    ctx.samplers
                        .texel_fetch_2d_16(sampler, x_ref, y_ref, lod_ref, active, out);
                    return;
                }
            }
            for_quads!(q, {
                texel_fetch_quad(regs, ctx, active, dst, x, y, lod, sampler, q);
            });
        }
        Op::TextureSize2D { dst, sampler, lod } => {
            exec_texture_size_2d(regs, ctx, dst, sampler, lod);
        }
        _ => exec_sample_cold(regs, ctx, active, op),
    }
}

#[inline(never)]
fn exec_texture_size_2d(regs: &mut [Lane16], ctx: &Ctx<'_>, dst: u16, sampler: u8, lod: u16) {
    let lod_i = regs
        .get(usize::from(lod))
        .map_or(0.0, |r| r.0[0].to_f32s()[0]) as i32;
    let (w, h) = ctx.samplers.texture_size_2d(sampler, lod_i);
    wr(regs, dst, Lane16::splat_f32(w));
    wr(regs, dst.wrapping_add(1), Lane16::splat_f32(h));
}

/// Cold texture forms (cube, array, 3D and shadow): one shared output array and borrowed
/// coordinate registers, outlined so the 2D path keeps a small frame.
#[cold]
#[inline(never)]
fn exec_sample_cold(regs: &mut [Lane16], ctx: &Ctx<'_>, active: &Lane16, op: Op) {
    let zero = Lane16::zero();
    let mut out = [Lane16::zero(); 4];
    match op {
        Op::SampleCube {
            dst,
            sampler,
            x,
            y,
            z,
        } => {
            let xv = regs.get(usize::from(x)).unwrap_or(&zero);
            let yv = regs.get(usize::from(y)).unwrap_or(&zero);
            let zv = regs.get(usize::from(z)).unwrap_or(&zero);
            ctx.samplers
                .sample_cube_16(sampler, xv, yv, zv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::SampleCubeLod {
            dst,
            sampler,
            dir,
            lod,
        } => {
            let x = regs.get(usize::from(dir)).unwrap_or(&zero);
            let y = regs.get(usize::from(dir.wrapping_add(1))).unwrap_or(&zero);
            let z = regs.get(usize::from(dir.wrapping_add(2))).unwrap_or(&zero);
            let lv = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers
                .sample_cube_lod_16(sampler as usize, x, y, z, lv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample2DShadow {
            dst,
            sampler,
            u,
            v,
            ref_z,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let rz = regs.get(usize::from(ref_z)).unwrap_or(&zero);
            let value = ctx
                .samplers
                .sample_2d_shadow_16(sampler as usize, uv, vv, rz, active);
            let old = rd(regs, dst);
            wr(regs, dst, Lane16::select(*active, value, old));
        }
        Op::Sample2DArray {
            dst,
            sampler,
            u,
            v,
            layer,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let lv = regs.get(usize::from(layer)).unwrap_or(&zero);
            ctx.samplers
                .sample_2d_array_16(sampler as usize, uv, vv, lv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample2DArrayLod {
            dst,
            sampler,
            uvl,
            lod,
        } => {
            let uv = regs.get(usize::from(uvl)).unwrap_or(&zero);
            let vv = regs.get(usize::from(uvl.wrapping_add(1))).unwrap_or(&zero);
            let lv = regs.get(usize::from(uvl.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers.sample_2d_array_lod_16(
                sampler as usize,
                uv,
                vv,
                lv,
                lod_v,
                active,
                &mut out,
            );
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample3D {
            dst,
            sampler,
            u,
            v,
            w,
        } => {
            let uv = regs.get(usize::from(u)).unwrap_or(&zero);
            let vv = regs.get(usize::from(v)).unwrap_or(&zero);
            let wv = regs.get(usize::from(w)).unwrap_or(&zero);
            ctx.samplers
                .sample_3d_16(sampler as usize, uv, vv, wv, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::Sample3DLod {
            dst,
            sampler,
            uvw,
            lod,
        } => {
            let uv = regs.get(usize::from(uvw)).unwrap_or(&zero);
            let vv = regs.get(usize::from(uvw.wrapping_add(1))).unwrap_or(&zero);
            let wv = regs.get(usize::from(uvw.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers
                .sample_3d_lod_16(sampler as usize, uv, vv, wv, lod_v, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TexelFetch2DArray {
            dst,
            sampler,
            xyl,
            lod,
        } => {
            let xv = regs.get(usize::from(xyl)).unwrap_or(&zero);
            let yv = regs.get(usize::from(xyl.wrapping_add(1))).unwrap_or(&zero);
            let lv = regs.get(usize::from(xyl.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers.texel_fetch_2d_array_16(
                sampler as usize,
                xv,
                yv,
                lv,
                lod_v,
                active,
                &mut out,
            );
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TexelFetch3D {
            dst,
            sampler,
            xyz,
            lod,
        } => {
            let xv = regs.get(usize::from(xyz)).unwrap_or(&zero);
            let yv = regs.get(usize::from(xyz.wrapping_add(1))).unwrap_or(&zero);
            let zv = regs.get(usize::from(xyz.wrapping_add(2))).unwrap_or(&zero);
            let lod_v = regs.get(usize::from(lod)).unwrap_or(&zero);
            ctx.samplers
                .texel_fetch_3d_16(sampler as usize, xv, yv, zv, lod_v, active, &mut out);
            write_batch_ref(regs, dst, active, &out);
        }
        Op::TextureSize3D { dst, sampler, lod } => {
            let lod_i = regs
                .get(usize::from(lod))
                .map_or(0.0, |r| r.0[0].to_f32s()[0]) as i32;
            let (w, h, d) = ctx.samplers.texture_size_3d(sampler as usize, lod_i);
            wr(regs, dst, Lane16::splat_f32(w as f32));
            wr(regs, dst.wrapping_add(1), Lane16::splat_f32(h as f32));
            wr(regs, dst.wrapping_add(2), Lane16::splat_f32(d as f32));
        }
        _ => {}
    }
}

/// Splits the register file into three sampler inputs and a mutable four-register window.
/// Returns `None` when an input overlaps the window or the window leaves the file.
#[inline]
fn sample_window3(
    regs: &mut [Lane16],
    dst: usize,
    i0: usize,
    i1: usize,
    i2: usize,
) -> Option<(&Lane16, &Lane16, &Lane16, &mut [Lane16; 4])> {
    let end = dst + 4;
    let overlaps = |i: usize| (dst..end).contains(&i);
    if end > regs.len() || overlaps(i0) || overlaps(i1) || overlaps(i2) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let pick = |i: usize| {
        if i < dst {
            head.get(i)
        } else {
            tail.get(i - end)
        }
    };
    Some((pick(i0)?, pick(i1)?, pick(i2)?, out))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_quad(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u16,
    u: u16,
    v: u16,
    sampler: u8,
    q: usize,
) {
    let q = q & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let uq = regs.get(usize::from(u)).map_or(Lane4::zero(), |r| r.0[q]);
    let vq = regs.get(usize::from(v)).map_or(Lane4::zero(), |r| r.0[q]);
    let out = ctx.samplers.sample_2d(sampler, uq, vq);
    write_quad_active(regs, dst, q, active.0[q], out);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sample_lod_quad(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u16,
    u: u16,
    v: u16,
    lod: u16,
    sampler: u8,
    q: usize,
) {
    let q = q & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let uq = regs.get(usize::from(u)).map_or(Lane4::zero(), |r| r.0[q]);
    let vq = regs.get(usize::from(v)).map_or(Lane4::zero(), |r| r.0[q]);
    let lq = regs.get(usize::from(lod)).map_or(Lane4::zero(), |r| r.0[q]);
    let out = ctx.samplers.sample_2d_lod(sampler, uq, vq, lq);
    write_quad_active(regs, dst, q, active.0[q], out);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn texel_fetch_quad(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    dst: u16,
    x: u16,
    y: u16,
    lod: u16,
    sampler: u8,
    q: usize,
) {
    let q = q & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let xq = regs.get(usize::from(x)).map_or(Lane4::zero(), |r| r.0[q]);
    let yq = regs.get(usize::from(y)).map_or(Lane4::zero(), |r| r.0[q]);
    let lq = regs.get(usize::from(lod)).map_or(Lane4::zero(), |r| r.0[q]);
    let out = ctx.samplers.texel_fetch_2d(sampler, xq, yq, lq);
    write_quad_active(regs, dst, q, active.0[q], out);
}

/// Samples `Sample2DLod` straight into `regs[dst..dst + 4]` when the inputs sit outside that
/// window and every lane is live; a partial batch merges through a temp, writing only active
/// lanes so inactive lanes keep their earlier values. Both interpreters call this, so
/// `wasm-opt -O3` cannot fold it into either dispatch loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_sample_lod_fast(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u16,
    u: u16,
    v: u16,
    sampler: u8,
    lod: u16,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, u_i, v_i, lod_i) = (
        usize::from(dst),
        usize::from(u),
        usize::from(v),
        usize::from(lod),
    );
    if all_active {
        if let Some((u_ref, v_ref, lod_ref, out)) = sample_window3(regs, dst_i, u_i, v_i, lod_i) {
            ctx.samplers
                .sample_2d_lod_16(sampler, u_ref, v_ref, lod_ref, active, out);
            return;
        }
    }
    let mut tmp = [Lane16::zero(); 4];
    if let (Some(u_ref), Some(v_ref), Some(lod_ref)) =
        (regs.get(u_i), regs.get(v_i), regs.get(lod_i))
    {
        ctx.samplers
            .sample_2d_lod_16(sampler, u_ref, v_ref, lod_ref, active, &mut tmp);
        merge_sampled_window(regs, dst_i, active, &tmp);
    } else {
        for_quads!(q, {
            sample_lod_quad(regs, ctx, active, dst, u, v, lod, sampler, q);
        });
    }
}

/// Fetches `TexelFetch2D` straight into `regs[dst..dst + 4]` under the same window rule and
/// active-lane merge as `exec_sample_lod_fast`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_texel_fetch_fast(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    active: &Lane16,
    all_active: bool,
    dst: u16,
    x: u16,
    y: u16,
    sampler: u8,
    lod: u16,
) {
    if !all_active && !active.mask_any() {
        return;
    }
    let (dst_i, x_i, y_i, lod_i) = (
        usize::from(dst),
        usize::from(x),
        usize::from(y),
        usize::from(lod),
    );
    if all_active {
        if let Some((x_ref, y_ref, lod_ref, out)) = sample_window3(regs, dst_i, x_i, y_i, lod_i) {
            ctx.samplers
                .texel_fetch_2d_16(sampler, x_ref, y_ref, lod_ref, active, out);
            return;
        }
    }
    let mut tmp = [Lane16::zero(); 4];
    if let (Some(x_ref), Some(y_ref), Some(lod_ref)) =
        (regs.get(x_i), regs.get(y_i), regs.get(lod_i))
    {
        ctx.samplers
            .texel_fetch_2d_16(sampler, x_ref, y_ref, lod_ref, active, &mut tmp);
        merge_sampled_window(regs, dst_i, active, &tmp);
    } else {
        for_quads!(q, {
            texel_fetch_quad(regs, ctx, active, dst, x, y, lod, sampler, q);
        });
    }
}

/// Canonical all-ones/zero lane mask from a truthy boolean lane: nonzero lanes become all-ones.
#[inline(always)]
fn mask_from_nonzero(v: Lane16) -> Lane16 {
    v.ne(Lane16::zero())
}

/// One `BitOp` over one quad on the host, matching `int_binop`'s float-encoded integer model.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn bit_bin_lane4_scalar(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        0 => a.int_binop(b, |p, q| p & q),
        1 => a.int_binop(b, |p, q| p | q),
        2 => a.int_binop(b, |p, q| p ^ q),
        3 => a.int_binop(b, |p, q| p << (q & 31)),
        4 => a.int_binop(b, |p, q| p >> (q & 31)),
        _ => a.int_binop(b, |p, q| ((p as u32) >> ((q as u32) & 31)) as i32),
    }
}

/// Converts four float-encoded integer lanes to `i32x4` bit patterns matching `int_bits`:
/// finite lanes truncate through `i64` and keep the low 32 bits; non-finite lanes are `0`.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn int_bits_lane4_v128(v: v128) -> v128 {
    let in_range = v128_and(
        f32x4_ge(v, f32x4_splat(-2147483648.0)),
        f32x4_lt(v, f32x4_splat(2147483648.0)),
    );
    if i8x16_bitmask(in_range) == 0xffff {
        return trunc_i32_bounded_v128(v);
    }
    // Finite lanes keep the low 32 bits of their truncated magnitude, then take the sign.
    let absv = f32x4_abs(v);
    let q = f32x4_trunc(f32x4_mul(absv, f32x4_splat(f32::from_bits(0x2f80_0000))));
    let r = f32x4_sub(absv, f32x4_mul(q, f32x4_splat(4294967296.0)));
    let half = f32x4_ge(r, f32x4_splat(2147483648.0));
    let shifted = f32x4_sub(r, v128_and(half, f32x4_splat(2147483648.0)));
    let bits = v128_or(
        trunc_i32_bounded_v128(shifted),
        v128_and(half, i32x4_splat(i32::MIN)),
    );
    let neg = f32x4_lt(v, f32x4_splat(0.0));
    let signed = Lane4::select(
        Lane4(neg),
        Lane4(i32x4_sub(i32x4_splat(0), bits)),
        Lane4(bits),
    )
    .0;
    // `as i64` saturates at `+-2^63`, whose low 32 bits are `-1` and `0`.
    let huge = f32x4_ge(absv, f32x4_splat(f32::from_bits(0x5f00_0000)));
    let huge_bits = v128_xor(i32x4_splat(-1), neg);
    let clamped = Lane4::select(Lane4(huge), Lane4(huge_bits), Lane4(signed)).0;
    let finite = f32x4_lt(absv, f32x4_splat(f32::INFINITY));
    Lane4::select(Lane4(finite), Lane4(clamped), Lane4(i32x4_splat(0))).0
}

/// One `BitOp` over one quad in `i32x4`: bitwise ops use one SIMD instruction and a uniform
/// shift uses one SIMD shift; varying shift counts use per-lane scalar shifts.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn bit_bin_lane4(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    let ai = int_bits_lane4_v128(a.0);
    let bi = int_bits_lane4_v128(b.0);
    let bits = match op {
        0 => v128_and(ai, bi),
        1 => v128_or(ai, bi),
        2 => v128_xor(ai, bi),
        3 | 4 | _ => {
            let shift = v128_and(bi, i32x4_splat(31));
            let first = i32x4_shuffle::<0, 0, 0, 0>(shift, shift);
            if i8x16_bitmask(i32x4_eq(shift, first)) == 0xffff {
                let amount = (i32x4_extract_lane::<0>(shift) as u32) & 31;
                match op {
                    3 => i32x4_shl(ai, amount),
                    4 => i32x4_shr(ai, amount),
                    _ => u32x4_shr(ai, amount),
                }
            } else {
                let sh = |x: i32, y: i32| match op {
                    3 => x << (y & 31),
                    4 => x >> (y & 31),
                    _ => ((x as u32) >> ((y as u32) & 31)) as i32,
                };
                let r = i32x4(
                    sh(i32x4_extract_lane::<0>(ai), i32x4_extract_lane::<0>(bi)),
                    sh(i32x4_extract_lane::<1>(ai), i32x4_extract_lane::<1>(bi)),
                    sh(i32x4_extract_lane::<2>(ai), i32x4_extract_lane::<2>(bi)),
                    sh(i32x4_extract_lane::<3>(ai), i32x4_extract_lane::<3>(bi)),
                );
                return Lane4(f32x4_convert_i32x4(r));
            }
        }
    };
    Lane4(f32x4_convert_i32x4(bits))
}

/// Host `BitOp` over one quad; see the wasm `i32x4` form above.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn bit_bin_lane4(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    bit_bin_lane4_scalar(op, a, b)
}

/// One `BitOp` over one quad, matching `int_binop`'s float-encoded integer model.
#[inline(never)]
fn bit_bin_quad(regs: &mut [Lane16], op: u8, dst: u16, a: u16, b: u16, q: usize) {
    let av = rd_lane4(regs, a, q);
    let bv = rd_lane4(regs, b, q);
    wr_lane4(regs, dst, q, bit_bin_lane4(op, av, bv));
}

/// One `BitOp` over all four quads of two registers, for the packed interpreter.
pub(super) fn bit_bin_lanes(op: u8, a: Lane16, b: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    for_quads!(q, {
        out.0[q] = bit_bin_lane4(op, a.0[q], b.0[q]);
    });
    out
}

/// Integer bitwise ALU over float-encoded lanes, outlined to keep the dispatch loop small.
#[cold]
#[inline(never)]
fn exec_bit_bin(regs: &mut [Lane16], op: u8, dst: u16, a: u16, b: u16) {
    for_quads!(q, {
        bit_bin_quad(regs, op, dst, a, b, q);
    });
}

/// One quad of a `BitUnOp` over the 32 bits of an integer lane, matching `int_binop`'s
/// `f32 -> i32` model. Outlined with GPR-half inputs and an xmm1 return, so the four calls in
/// `exec_bit_un` keep no vector live across a call.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn bit_un_lane(op: u32, lo: u64, hi: u64) -> Lane4 {
    let l = lane4_from_halves(lo, hi);
    let op = match op {
        0 => BitUnOp::BitCount,
        1 => BitUnOp::FindLsb,
        2 => BitUnOp::FindMsb,
        3 => BitUnOp::FindMsbU,
        _ => BitUnOp::BitfieldReverse,
    };
    l.int_binop(l, |p, _| match op {
        BitUnOp::BitCount => p.count_ones() as i32,
        BitUnOp::FindLsb => {
            if p == 0 {
                -1
            } else {
                p.trailing_zeros() as i32
            }
        }
        // GLES 3.00: -1 for 0 and -1, else the top one bit of a positive value or the top
        // zero bit of a negative one. The frontend only emits this for signed ints.
        BitUnOp::FindMsb => {
            if p == 0 {
                -1
            } else if p > 0 {
                31 - p.leading_zeros() as i32
            } else {
                31 - (!p).leading_zeros() as i32
            }
        }
        // GLES 3.00 `findMSB` on a `uint`: the top set bit of the 32-bit pattern, `-1` for 0.
        BitUnOp::FindMsbU => {
            let u = p as u32;
            if u == 0 {
                -1
            } else {
                31 - u.leading_zeros() as i32
            }
        }
        BitUnOp::BitfieldReverse => p.reverse_bits(),
    })
}

/// `f32 -> i64 -> i32`, the integer-lane model `math::int_bits` uses (non-finite lanes are 0).
#[inline(always)]
fn int_lane(v: f32) -> i32 {
    if v.is_finite() {
        (v as i64) as i32
    } else {
        0
    }
}

/// GLES 3.00 `bitfieldExtract` on one lane. An out-of-range `offset`/`bits` is undefined in the
/// spec, so this returns `0` there instead of shifting by more than 31.
fn bitfield_extract_lane(val: f32, offset: i32, bits: i32, signed: bool) -> f32 {
    if bits <= 0 || offset < 0 || i64::from(offset) + i64::from(bits) > 32 {
        return 0.0;
    }
    let mask = if bits == 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    let field = ((int_lane(val) as u32) >> offset) & mask;
    if signed {
        let shift = 32 - bits;
        (((field << shift) as i32) >> shift) as f32
    } else {
        (field as i32) as f32
    }
}

/// GLES 3.00 `bitfieldInsert` on one lane. An out-of-range `offset`/`bits` returns `base`.
fn bitfield_insert_lane(base: f32, insert: f32, offset: i32, bits: i32) -> f32 {
    if bits <= 0 || offset < 0 || i64::from(offset) + i64::from(bits) > 32 {
        return base;
    }
    let field = if bits == 32 {
        u32::MAX
    } else {
        (1u32 << bits) - 1
    };
    let mask = field << offset;
    let b = int_lane(base) as u32;
    let i = (int_lane(insert) as u32) << offset;
    ((b & !mask) | (i & mask)) as i32 as f32
}

/// One whole-register bit intrinsic over every lane.
#[inline(never)]
fn exec_bit_un(regs: &mut [Lane16], op: BitUnOp, dst: u16, src: u16) {
    let code = op as u32;
    for_quads!(q, {
        let v = rd_lane4(regs, src, q);
        let (lo, hi) = lane4_halves(v);
        wr_lane4(regs, dst, q, bit_un_lane(code, lo, hi));
    });
}

/// `bitfieldExtract`/`bitfieldInsert` over every lane; the offset and bits are scalar registers.
#[inline(never)]
fn exec_bitfield(regs: &mut [Lane16], op: Op) {
    match op {
        Op::BitfieldExtract {
            dst,
            val,
            offset,
            bits,
            signed,
        } => {
            let (offset, bits) = (
                int_lane(rd(regs, offset).to_array()[0]),
                int_lane(rd(regs, bits).to_array()[0]),
            );
            let vals = rd(regs, val).to_array();
            let mut out = [0.0f32; 16];
            for (lane, value) in out.iter_mut().enumerate() {
                *value = bitfield_extract_lane(vals[lane], offset, bits, signed);
            }
            wr(regs, dst, Lane16::from_array(out));
        }
        Op::BitfieldInsert {
            dst,
            base,
            insert,
            offset,
            bits,
        } => {
            let (offset, bits) = (
                int_lane(rd(regs, offset).to_array()[0]),
                int_lane(rd(regs, bits).to_array()[0]),
            );
            let bases = rd(regs, base).to_array();
            let inserts = rd(regs, insert).to_array();
            let mut out = [0.0f32; 16];
            for lane in 0..16usize {
                out[lane] = bitfield_insert_lane(bases[lane], inserts[lane], offset, bits);
            }
            wr(regs, dst, Lane16::from_array(out));
        }
        _ => {}
    }
}

/// One `BitCast` lane. An integer register holds a whole `f32`, so its bits round-trip through
/// the same `f32 -> i64 -> i32` model as `int_binop`; a float's bits come from `to_bits`.
#[inline(always)]
fn bit_cast_lane(l: Lane4, kind: BitCast) -> Lane4 {
    let v = l.to_f32s();
    let cast = |x: f32| match kind {
        BitCast::FloatToInt => (x.to_bits() as i32) as f32,
        BitCast::FloatToUint => x.to_bits() as f32,
        // A non-finite integer lane becomes 0 rather than a saturated bit pattern.
        BitCast::ToFloat => f32::from_bits(if x.is_finite() { (x as i64) as u32 } else { 0 }),
    };
    Lane4::from_f32s(cast(v[0]), cast(v[1]), cast(v[2]), cast(v[3]))
}

/// One lane-selected write, shared by every masked ALU form.
#[inline(always)]
fn masked_write(regs: &mut [Lane16], dst: u16, v: Lane16, active: &Lane16, all_active: bool) {
    let old = rd(regs, dst);
    wr(
        regs,
        dst,
        if all_active {
            v
        } else {
            Lane16::select(*active, v, old)
        },
    );
}

/// Masked ALU writes, outlined: a lane-varying `if` is common enough to keep this on the hot
/// path, but its extra `select` still costs more than a plain write.
#[inline(never)]
fn exec_masked_alu(regs: &mut [Lane16], op: Op, active: &Lane16, all_active: bool) {
    match op {
        Op::MaskedSub { dst, a, b } => {
            let v = rd(regs, a).sub(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMul { dst, a, b } => {
            let v = rd(regs, a).mul(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMulAdd { dst, a, b, c } => {
            let v = rd(regs, a).mul_add(rd(regs, b), rd(regs, c));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedMov { dst, src } => {
            let v = rd(regs, src);
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedAdd { dst, a, b } => {
            let v = rd(regs, a).add(rd(regs, b));
            masked_write(regs, dst, v, active, all_active);
        }
        Op::MaskedClearIf { dst, cond } => {
            let mask = active.and(mask_from_nonzero(rd(regs, cond)));
            let old = rd(regs, dst);
            wr(regs, dst, old.andnot(mask));
        }
        _ => {}
    }
}

/// One `VecBinOp` over one 2x2 quad, matching `bin_apply` lane for lane.
#[inline(always)]
fn bin_apply4(op: VecBinOp, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        VecBinOp::Add => a.add(b),
        VecBinOp::Sub => a.sub(b),
        VecBinOp::Mul => a.mul(b),
        VecBinOp::Div => a.div(b),
        VecBinOp::Min => a.min(b),
        VecBinOp::Max => a.max(b),
        VecBinOp::Step => b.ge(a).and(Lane4::splat_f32(1.0)),
        VecBinOp::StepR => a.ge(b).and(Lane4::splat_f32(1.0)),
        VecBinOp::SubR => b.sub(a),
        VecBinOp::DivR => b.div(a),
    }
}

/// One `VecUnOp` over one 2x2 quad.
#[inline(always)]
fn un_apply4(op: VecUnOp, a: Lane4) -> Lane4 {
    match op {
        VecUnOp::Neg => a.neg(),
        VecUnOp::Abs => a.abs(),
        VecUnOp::Sqrt => a.sqrt(),
        VecUnOp::Floor => a.floor(),
        VecUnOp::Fract => a.fract(),
        VecUnOp::Exp => a.exp(),
        VecUnOp::Exp2 => a.exp2(),
        VecUnOp::Sin => a.sin(),
        VecUnOp::Cos => a.cos(),
    }
}

/// One `VecBinOp` over a `Lane16` for the checked fallback.
#[inline(always)]
fn bin_apply(op: VecBinOp, a: Lane16, b: Lane16) -> Lane16 {
    a.map2(b, |x, y| bin_apply4(op, x, y))
}

/// One `VecUnOp` over a `Lane16` for the checked fallback.
#[inline(always)]
fn un_apply(op: VecUnOp, a: Lane16) -> Lane16 {
    a.map1(|l| un_apply4(op, l))
}

#[inline(never)]
fn un_math_quad<R: RegFile>(regs: &mut R, op: VecUnOp, dst: u16, src: u16, q: u8) {
    let v = regs.get_q4(src, q);
    regs.set_q4(dst, q, un_apply4(op, v));
}

/// One register of a heavy `VecUn`, one live quad at a time; a dead quad keeps its old lanes.
#[inline(never)]
fn un_math_quad_reg<R: RegFile>(regs: &mut R, op: VecUnOp, dst: u16, src: u16, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            un_math_quad(regs, op, dst, src, q as u8);
        }
    });
}

/// Computes a heavy `VecUn` one live quad at a time, matching the scalar transcendental path.
#[inline(never)]
fn exec_vec_un_math<R: RegFile>(
    regs: &mut R,
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    for l in 0..u16::from(count) {
        un_math_quad_reg(regs, op, dst.wrapping_add(l), src.wrapping_add(l), active);
    }
}

#[inline(never)]
fn vec_mov_one(d: &mut Lane16, src: &Lane16) {
    *d = *src;
}

#[inline(never)]
fn vec_masked_mov_one(d: &mut Lane16, src: &Lane16, active: &Lane16) {
    for_quads!(q, {
        d.0[q] = Lane4::select(active.0[q], src.0[q], d.0[q]);
    });
}

#[inline(never)]
fn vec_bin_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bin_apply4(op, av, bv);
    });
}

#[inline(never)]
fn vec_bin_s_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, s: &Lane16) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bin_apply4(op, av, s.0[q]);
    });
}

#[inline(never)]
fn vec_un_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>) {
    for_quads!(q, {
        let sv = match src {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = un_apply4(op, sv);
    });
}

#[inline(never)]
fn vec_un_math_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            let sv = match src {
                Some(v) => v.0[q],
                None => d.0[q],
            };
            d.0[q] = un_apply4(op, sv);
        }
    });
}

#[inline(never)]
fn vec_fmadd_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_add(s.0[q], cv);
    });
}

#[inline(never)]
fn vec_masked_fmadd_s_one(
    d: &mut Lane16,
    a: Option<&Lane16>,
    s: &Lane16,
    c: Option<&Lane16>,
    active: &Lane16,
    all_active: bool,
) {
    for_quads!(q, {
        let old = d.0[q];
        let av = match a {
            Some(v) => v.0[q],
            None => old,
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => old,
        };
        let v = av.mul_add(s.0[q], cv);
        d.0[q] = if all_active {
            v
        } else {
            Lane4::select(active.0[q], v, old)
        };
    });
}

#[inline(never)]
fn vec_fmadd_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_add(bv, cv);
    });
}

#[inline(never)]
fn vec_fmsub_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let cv = match c {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = av.mul_sub(s.0[q], cv);
    });
}

#[inline(never)]
fn vec_select_one(d: &mut Lane16, cond: &Lane16, t: Option<&Lane16>, f: Option<&Lane16>) {
    for_quads!(q, {
        let tv = match t {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let fv = match f {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = Lane4::select(cond.0[q], tv, fv);
    });
}

#[inline(never)]
fn vec_mix_s_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, t: &Lane16) {
    for_quads!(q, {
        let av = match a {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        let bv = match b {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = bv.sub(av).mul_add(t.0[q], av);
    });
}

#[inline(never)]
fn vec_clamp_s_one(d: &mut Lane16, src: Option<&Lane16>, lo: &Lane16, hi: &Lane16) {
    for_quads!(q, {
        let sv = match src {
            Some(v) => v.0[q],
            None => d.0[q],
        };
        d.0[q] = sv.max(lo.0[q]).min(hi.0[q]);
    });
}

#[inline(never)]
fn exec_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) {
    if try_vec_mov(regs, dst, src, count).is_none() {
        vec_mov_checked(regs, dst, src, count);
    }
}

#[inline(always)]
fn try_vec_mov(regs: &mut [Lane16], dst: u16, src: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 || dst == src {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_win = split.pick(usize::from(src), count_i)?;
    let dst_win = split.dst;
    for (d, v) in dst_win.iter_mut().zip(src_win) {
        vec_mov_one(d, v);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_mov_checked(regs: &mut [Lane16], dst: u16, src: u16, count: u8) {
    for k in 0..u16::from(count) {
        let v = rd(regs, src.wrapping_add(k));
        wr(regs, dst.wrapping_add(k), v);
    }
}

#[inline(never)]
fn exec_vec_masked_mov(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    if try_vec_masked_mov(regs, dst, src, count, active, all_active).is_none() {
        vec_masked_mov_checked(regs, dst, src, count, active, all_active);
    }
}

#[inline(always)]
fn try_vec_masked_mov(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 || dst == src {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_win = split.pick(usize::from(src), count_i)?;
    let dst_win = split.dst;
    if all_active {
        for (d, v) in dst_win.iter_mut().zip(src_win) {
            vec_mov_one(d, v);
        }
    } else {
        for (d, v) in dst_win.iter_mut().zip(src_win) {
            vec_masked_mov_one(d, v, active);
        }
    }
    Some(())
}

/// One register of the checked masked-move loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn vec_masked_mov_step(regs: &mut [Lane16], dst_src: u32, active: &Lane16, flags: u32) {
    let dst = dst_src as u16;
    let src = (dst_src >> 16) as u16;
    let k = (flags & 0xff) as u16;
    let all_active = flags & 0x100 != 0;
    let v = rd(regs, src.wrapping_add(k));
    let d = dst.wrapping_add(k);
    let old = rd(regs, d);
    wr(
        regs,
        d,
        if all_active {
            v
        } else {
            Lane16::select(*active, v, old)
        },
    );
}

#[cold]
#[inline(never)]
fn vec_masked_mov_checked(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    let dst_src = u32::from(dst) | (u32::from(src) << 16);
    let flags = if all_active { 0x100 } else { 0 };
    for k in 0..u16::from(count) {
        vec_masked_mov_step(regs, dst_src, active, flags | u32::from(k));
    }
}

#[inline(never)]
fn exec_vec_bin(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, count: u8) {
    if try_vec_bin(regs, op, dst, a, b, count).is_none() {
        vec_bin_checked(regs, op, dst, a, b, count);
    }
}

#[inline(always)]
fn try_vec_bin(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    b: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        vec_bin_one(op, d, av, bv);
    }
    Some(())
}

/// One register of the checked binary loop; the caller's loop keeps no vector across its stack
/// check.
#[inline(never)]
fn vec_bin_step(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, k: u16) {
    let v = bin_apply(op, rd(regs, a.wrapping_add(k)), rd(regs, b.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_bin_checked(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, b: u16, count: u8) {
    for k in 0..u16::from(count) {
        vec_bin_step(regs, op, dst, a, b, k);
    }
}

#[inline(never)]
fn exec_vec_bin_s(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, s: u16, count: u8) {
    if try_vec_bin_s(regs, op, dst, a, s, count).is_none() {
        vec_bin_s_checked(regs, op, dst, a, s, count);
    }
}

#[inline(always)]
fn try_vec_bin_s(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    s: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let a_in = usize::from(a) == split.dst_start;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        vec_bin_s_one(op, d, av, s_ref);
    }
    Some(())
}

/// One register of the checked scalar-binary loop. The scalar snapshot crosses in eight GPR
/// halves, so the caller's loop keeps no vector live across its stack check.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_bin_s_step(
    regs: &mut [Lane16],
    op: VecBinOp,
    dst: u16,
    a: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = bin_apply(op, rd(regs, a.wrapping_add(k)), sv);
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_bin_s_checked(regs: &mut [Lane16], op: VecBinOp, dst: u16, a: u16, s: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_bin_s_step(regs, op, dst, a, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
fn exec_vec_un(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) {
    if try_vec_un(regs, op, dst, src, count).is_none() {
        vec_un_checked(regs, op, dst, src, count);
    }
}

#[inline(always)]
fn try_vec_un(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_un_one(op, d, sv);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_un_checked(regs: &mut [Lane16], op: VecUnOp, dst: u16, src: u16, count: u8) {
    for k in 0..u16::from(count) {
        let v = un_apply(op, rd(regs, src.wrapping_add(k)));
        wr(regs, dst.wrapping_add(k), v);
    }
}

#[inline(never)]
fn exec_vec_un_math_slice(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    if try_vec_un_math_slice(regs, op, count, dst, src, active).is_none() {
        vec_un_math_checked(regs, op, count, dst, src, active);
    }
}

#[inline(always)]
fn try_vec_un_math_slice(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_un_math_one(op, d, sv, active);
    }
    Some(())
}

#[cold]
#[inline(never)]
fn vec_un_math_checked(
    regs: &mut [Lane16],
    op: VecUnOp,
    count: u8,
    dst: u16,
    src: u16,
    active: &Lane16,
) {
    for l in 0..u16::from(count) {
        for q in 0..4u8 {
            if !active.0[usize::from(q & 3)].mask_any() {
                continue;
            }
            let v = get_q4(regs, src.wrapping_add(l), q);
            set_q4(regs, dst.wrapping_add(l), q, un_apply4(op, v));
        }
    }
}

#[inline(never)]
fn exec_vec_fmadd_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    if try_vec_fmadd_s(regs, dst, a, s, c, count).is_none() {
        vec_fmadd_s_checked(regs, dst, a, s, c, count);
    }
}

#[inline(always)]
fn try_vec_fmadd_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmadd_s_one(d, av, s_ref, cv);
    }
    Some(())
}

/// One register of the checked scalar-fmadd loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_fmadd_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = rd(regs, a.wrapping_add(k)).mul_add(sv, rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmadd_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_fmadd_s_step(regs, dst, a, c, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
fn exec_vec_masked_fmadd_s(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    if try_vec_masked_fmadd_s(regs, dst, a, s, c, count, active, all_active).is_none() {
        vec_masked_fmadd_s_checked(regs, dst, a, s, c, count, active, all_active);
    }
}

#[inline(always)]
fn try_vec_masked_fmadd_s(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_masked_fmadd_s_one(d, av, s_ref, cv, active, all_active);
    }
    Some(())
}

/// One quad of the checked masked fmadd loop; it writes the quad directly so the caller's loop
/// keeps only scalar operands across its stack check.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn masked_fmadd_s_quad(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    q: u8,
    s0: u32,
    s1: u32,
    s2: u32,
    s3: u32,
    active: &Lane16,
    all_active: bool,
) {
    let sv = Lane4::from_f32s(
        f32::from_bits(s0),
        f32::from_bits(s1),
        f32::from_bits(s2),
        f32::from_bits(s3),
    );
    let v = get_q4(regs, a, q).mul_add(sv, get_q4(regs, c, q));
    let old = get_q4(regs, dst, q);
    let out = if all_active {
        v
    } else {
        Lane4::select(active.0[usize::from(q)], v, old)
    };
    set_q4(regs, dst, q, out);
}

#[cold]
#[inline(never)]
fn vec_masked_fmadd_s_checked(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    s: u16,
    c: u16,
    count: u8,
    active: &Lane16,
    all_active: bool,
) {
    let count = u16::from(count);
    for_quads!(q, {
        let q = q as u8;
        let sv = get_q4(regs, s, q).to_bits();
        for k in 0..count {
            masked_fmadd_s_quad(
                regs,
                dst.wrapping_add(k),
                a.wrapping_add(k),
                c.wrapping_add(k),
                q,
                sv[0],
                sv[1],
                sv[2],
                sv[3],
                active,
                all_active,
            );
        }
    });
}

#[inline(never)]
fn exec_vec_fmadd(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) {
    if try_vec_fmadd(regs, dst, a, b, c, count).is_none() {
        vec_fmadd_checked(regs, dst, a, b, c, count);
    }
}

#[inline(always)]
fn try_vec_fmadd(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmadd_one(d, av, bv, cv);
    }
    Some(())
}

/// One register of the checked fmadd loop; the caller's loop keeps no vector across its stack
/// check.
#[inline(never)]
fn vec_fmadd_step(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, k: u16) {
    let v = rd(regs, a.wrapping_add(k))
        .mul_add(rd(regs, b.wrapping_add(k)), rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmadd_checked(regs: &mut [Lane16], dst: u16, a: u16, b: u16, c: u16, count: u8) {
    for k in 0..u16::from(count) {
        vec_fmadd_step(regs, dst, a, b, c, k);
    }
}

#[inline(never)]
fn exec_vec_fmsub_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    if try_vec_fmsub_s(regs, dst, a, s, c, count).is_none() {
        vec_fmsub_s_checked(regs, dst, a, s, c, count);
    }
}

#[inline(always)]
fn try_vec_fmsub_s(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let c_in = usize::from(c) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let c_win = if c_in {
        None
    } else {
        Some(split.pick(usize::from(c), count_i)?)
    };
    let s_ref = split.pick(usize::from(s), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut c_it = c_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let cv = c_it.as_mut().and_then(|it| it.next());
        vec_fmsub_s_one(d, av, s_ref, cv);
    }
    Some(())
}

/// One register of the checked scalar-fmsub loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_fmsub_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    c: u16,
    k: u16,
    s0l: u64,
    s0h: u64,
    s1l: u64,
    s1h: u64,
    s2l: u64,
    s2h: u64,
    s3l: u64,
    s3h: u64,
) {
    let sv = Lane16([
        lane4_from_halves(s0l, s0h),
        lane4_from_halves(s1l, s1h),
        lane4_from_halves(s2l, s2h),
        lane4_from_halves(s3l, s3h),
    ]);
    let v = rd(regs, a.wrapping_add(k)).mul_sub(sv, rd(regs, c.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_fmsub_s_checked(regs: &mut [Lane16], dst: u16, a: u16, s: u16, c: u16, count: u8) {
    let sv = rd(regs, s);
    let (s0l, s0h) = lane4_halves(sv.0[0]);
    let (s1l, s1h) = lane4_halves(sv.0[1]);
    let (s2l, s2h) = lane4_halves(sv.0[2]);
    let (s3l, s3h) = lane4_halves(sv.0[3]);
    for k in 0..u16::from(count) {
        vec_fmsub_s_step(regs, dst, a, c, k, s0l, s0h, s1l, s1h, s2l, s2h, s3l, s3h);
    }
}

#[inline(never)]
fn exec_vec_select(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    if try_vec_select(regs, dst, cond, t, f, count).is_none() {
        vec_select_checked(regs, dst, cond, t, f, count);
    }
}

#[inline(always)]
fn try_vec_select(
    regs: &mut [Lane16],
    dst: u16,
    cond: u16,
    t: u16,
    f: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let t_in = usize::from(t) == dst_i;
    let f_in = usize::from(f) == dst_i;
    let t_win = if t_in {
        None
    } else {
        Some(split.pick(usize::from(t), count_i)?)
    };
    let f_win = if f_in {
        None
    } else {
        Some(split.pick(usize::from(f), count_i)?)
    };
    let cond_ref = mask_from_nonzero(*split.pick(usize::from(cond), 1)?.first()?);
    let dst_win = split.dst;
    let mut t_it = t_win.map(|w| w.iter());
    let mut f_it = f_win.map(|w| w.iter());
    for d in dst_win {
        let tv = t_it.as_mut().and_then(|it| it.next());
        let fv = f_it.as_mut().and_then(|it| it.next());
        vec_select_one(d, &cond_ref, tv, fv);
    }
    Some(())
}

/// One register of the checked select loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_select_step(
    regs: &mut [Lane16],
    dst: u16,
    t: u16,
    f: u16,
    k: u16,
    c0l: u64,
    c0h: u64,
    c1l: u64,
    c1h: u64,
    c2l: u64,
    c2h: u64,
    c3l: u64,
    c3h: u64,
) {
    let cv = Lane16([
        lane4_from_halves(c0l, c0h),
        lane4_from_halves(c1l, c1h),
        lane4_from_halves(c2l, c2h),
        lane4_from_halves(c3l, c3h),
    ]);
    let v = Lane16::select(cv, rd(regs, t.wrapping_add(k)), rd(regs, f.wrapping_add(k)));
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_select_checked(regs: &mut [Lane16], dst: u16, cond: u16, t: u16, f: u16, count: u8) {
    let cv = mask_from_nonzero(rd(regs, cond));
    let (c0l, c0h) = lane4_halves(cv.0[0]);
    let (c1l, c1h) = lane4_halves(cv.0[1]);
    let (c2l, c2h) = lane4_halves(cv.0[2]);
    let (c3l, c3h) = lane4_halves(cv.0[3]);
    for k in 0..u16::from(count) {
        vec_select_step(regs, dst, t, f, k, c0l, c0h, c1l, c1h, c2l, c2h, c3l, c3h);
    }
}

#[inline(never)]
fn exec_vec_mix_s(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    if try_vec_mix_s(regs, dst, a, b, t, count).is_none() {
        vec_mix_s_checked(regs, dst, a, b, t, count);
    }
}

#[inline(always)]
fn try_vec_mix_s(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let dst_i = split.dst_start;
    let a_in = usize::from(a) == dst_i;
    let b_in = usize::from(b) == dst_i;
    let a_win = if a_in {
        None
    } else {
        Some(split.pick(usize::from(a), count_i)?)
    };
    let b_win = if b_in {
        None
    } else {
        Some(split.pick(usize::from(b), count_i)?)
    };
    let t_ref = split.pick(usize::from(t), 1)?.first()?;
    let dst_win = split.dst;
    let mut a_it = a_win.map(|w| w.iter());
    let mut b_it = b_win.map(|w| w.iter());
    for d in dst_win {
        let av = a_it.as_mut().and_then(|it| it.next());
        let bv = b_it.as_mut().and_then(|it| it.next());
        vec_mix_s_one(d, av, bv, t_ref);
    }
    Some(())
}

/// One register of the checked mix loop.
#[inline(never)]
#[allow(improper_ctypes_definitions, clippy::too_many_arguments)]
extern "C" fn vec_mix_s_step(
    regs: &mut [Lane16],
    dst: u16,
    a: u16,
    b: u16,
    k: u16,
    t0l: u64,
    t0h: u64,
    t1l: u64,
    t1h: u64,
    t2l: u64,
    t2h: u64,
    t3l: u64,
    t3h: u64,
) {
    let tv = Lane16([
        lane4_from_halves(t0l, t0h),
        lane4_from_halves(t1l, t1h),
        lane4_from_halves(t2l, t2h),
        lane4_from_halves(t3l, t3h),
    ]);
    let av = rd(regs, a.wrapping_add(k));
    let v = rd(regs, b.wrapping_add(k)).sub(av).mul_add(tv, av);
    wr(regs, dst.wrapping_add(k), v);
}

#[cold]
#[inline(never)]
fn vec_mix_s_checked(regs: &mut [Lane16], dst: u16, a: u16, b: u16, t: u16, count: u8) {
    let tv = rd(regs, t);
    let (t0l, t0h) = lane4_halves(tv.0[0]);
    let (t1l, t1h) = lane4_halves(tv.0[1]);
    let (t2l, t2h) = lane4_halves(tv.0[2]);
    let (t3l, t3h) = lane4_halves(tv.0[3]);
    for k in 0..u16::from(count) {
        vec_mix_s_step(regs, dst, a, b, k, t0l, t0h, t1l, t1h, t2l, t2h, t3l, t3h);
    }
}

#[inline(never)]
fn exec_vec_clamp_s(regs: &mut [Lane16], dst: u16, src: u16, lo: u16, hi: u16, count: u8) {
    if try_vec_clamp_s(regs, dst, src, lo, hi, count).is_none() {
        vec_clamp_s_checked(regs, dst, src, lo, hi, count);
    }
}

#[inline(always)]
fn try_vec_clamp_s(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    lo: u16,
    hi: u16,
    count: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let src_in = usize::from(src) == split.dst_start;
    let src_win = if src_in {
        None
    } else {
        Some(split.pick(usize::from(src), count_i)?)
    };
    let lo_ref = split.pick(usize::from(lo), 1)?.first()?;
    let hi_ref = split.pick(usize::from(hi), 1)?.first()?;
    let dst_win = split.dst;
    let mut s_it = src_win.map(|w| w.iter());
    for d in dst_win {
        let sv = s_it.as_mut().and_then(|it| it.next());
        vec_clamp_s_one(d, sv, lo_ref, hi_ref);
    }
    Some(())
}

/// One quad of the checked clamp loop; it writes the quad directly so the caller's loop keeps
/// only scalar operands across its stack check.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn clamp_s_quad(
    regs: &mut [Lane16],
    dst: u16,
    src: u16,
    q: u8,
    lo0: u32,
    lo1: u32,
    lo2: u32,
    lo3: u32,
    hi0: u32,
    hi1: u32,
    hi2: u32,
    hi3: u32,
) {
    let lov = Lane4::from_f32s(
        f32::from_bits(lo0),
        f32::from_bits(lo1),
        f32::from_bits(lo2),
        f32::from_bits(lo3),
    );
    let hiv = Lane4::from_f32s(
        f32::from_bits(hi0),
        f32::from_bits(hi1),
        f32::from_bits(hi2),
        f32::from_bits(hi3),
    );
    let v = get_q4(regs, src, q).max(lov).min(hiv);
    set_q4(regs, dst, q, v);
}

#[cold]
#[inline(never)]
fn vec_clamp_s_checked(regs: &mut [Lane16], dst: u16, src: u16, lo: u16, hi: u16, count: u8) {
    let count = u16::from(count);
    for_quads!(q, {
        let q = q as u8;
        let lov = get_q4(regs, lo, q).to_bits();
        let hiv = get_q4(regs, hi, q).to_bits();
        for k in 0..count {
            clamp_s_quad(
                regs,
                dst.wrapping_add(k),
                src.wrapping_add(k),
                q,
                lov[0],
                lov[1],
                lov[2],
                lov[3],
                hiv[0],
                hiv[1],
                hiv[2],
                hiv[3],
            );
        }
    });
}

/// Runs one elementwise vector op. One shared body keeps both interpreters from carrying their
/// own copy, and its two call sites keep `wasm-opt -O3` from folding it into `fast_op::run`.
#[inline(never)]
fn exec_vec_op(regs: &mut [Lane16], op: Op, active: &Lane16, all_active: bool) {
    match op {
        Op::VecMov { count, dst, src } => exec_vec_mov(regs, dst, src, count),
        Op::VecMaskedMov { count, dst, src } => {
            exec_vec_masked_mov(regs, dst, src, count, active, all_active);
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => exec_vec_bin(regs, op, dst, a, b, count),
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => exec_vec_bin_s(regs, op, dst, a, s, count),
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => match op {
            VecUnOp::Exp | VecUnOp::Exp2 | VecUnOp::Sin | VecUnOp::Cos => {
                exec_vec_un_math_slice(regs, op, count, dst, src, active);
            }
            _ => exec_vec_un(regs, op, dst, src, count),
        },
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_fmadd_s(regs, dst, a, s, c, count);
        }
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_masked_fmadd_s(regs, dst, a, s, c, count, active, all_active);
        }
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => {
            exec_vec_fmadd(regs, dst, a, b, c, count);
        }
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            exec_vec_fmsub_s(regs, dst, a, s, c, count);
        }
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => {
            exec_vec_select(regs, dst, cond, t, f, count);
        }
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => {
            exec_vec_mix_s(regs, dst, a, b, t, count);
        }
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => {
            exec_vec_clamp_s(regs, dst, src, lo, hi, count);
        }
        _ => {}
    }
}

#[inline(always)]
fn vec_load_input(regs: &mut [Lane16], inputs: &[Lane16], dst: u16, slot: u16, count: u8) -> bool {
    let count_i = usize::from(count);
    if count_i == 0 {
        return true;
    }
    let dst_i = usize::from(dst);
    let Some(dst_end) = dst_i.checked_add(count_i) else {
        return false;
    };
    if dst_end > regs.len() || dst_end > 0x1_0000 {
        return false;
    }
    let slot_i = usize::from(slot);
    let Some(src_win) = inputs.get(slot_i..slot_i + count_i) else {
        return false;
    };
    let Some(dst_win) = regs.get_mut(dst_i..dst_end) else {
        return false;
    };
    for (d, v) in dst_win.iter_mut().zip(src_win) {
        vec_mov_one(d, v);
    }
    true
}

#[cold]
#[inline(never)]
fn vec_load_input_checked(regs: &mut [Lane16], inputs: &[Lane16], dst: u16, slot: u16, count: u8) {
    for k in 0..u16::from(count) {
        let v = match inputs.get(usize::from(slot) + usize::from(k)) {
            Some(v) => *v,
            None => Lane16::zero(),
        };
        if let Some(d) = regs.get_mut(usize::from(dst.wrapping_add(k))) {
            *d = v;
        }
    }
}

#[inline(never)]
fn store_output_one(out: &mut Lane16, value: &Lane16, active: &Lane16, all_active: bool) {
    for_quads!(q, {
        out.0[q] = if all_active {
            value.0[q]
        } else {
            Lane4::select(active.0[q], value.0[q], out.0[q])
        };
    });
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn vec_store_output(
    regs: &[Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    src: u16,
    slot: u16,
    count: u8,
) -> bool {
    let count_i = usize::from(count);
    if count_i == 0 {
        return true;
    }
    let src_i = usize::from(src);
    let Some(src_end) = src_i.checked_add(count_i) else {
        return false;
    };
    if src_end > regs.len() || src_end > 0x1_0000 {
        return false;
    }
    let Some(src_win) = regs.get(src_i..src_end) else {
        return false;
    };
    let slot_i = usize::from(slot);
    if fragment {
        let Some(frag) = outs.frag.as_mut() else {
            return true;
        };
        let flat: &mut [Lane16] = frag.as_flattened_mut();
        let limit = (MAX_OUTS * 4).min(flat.len());
        if slot_i >= limit {
            return true;
        }
        let n = count_i.min(limit - slot_i);
        let Some(src_part) = src_win.get(..n) else {
            return false;
        };
        let Some(out_part) = flat.get_mut(slot_i..slot_i + n) else {
            return false;
        };
        for (out, value) in out_part.iter_mut().zip(src_part) {
            store_output_one(out, value, active, all_active);
        }
        true
    } else {
        let Some(v_out) = outs.vert.as_mut() else {
            return true;
        };
        let v_out: &mut [Lane16] = v_out;
        let n = count_i.min(v_out.len().saturating_sub(slot_i));
        if n == 0 {
            return true;
        }
        let Some(src_part) = src_win.get(..n) else {
            return false;
        };
        for (out, value) in v_out.iter_mut().skip(slot_i).take(n).zip(src_part) {
            vec_mov_one(out, value);
        }
        true
    }
}

/// One register of the checked store-output loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn vec_store_output_step(
    regs: &[Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    flags: u32,
    src_slot: u32,
) {
    let k = (flags & 0xff) as u16;
    let all_active = flags & 0x100 != 0;
    let fragment = flags & 0x200 != 0;
    let value = rd(regs, (src_slot as u16).wrapping_add(k));
    let slot = usize::from((src_slot >> 16) as u16) + usize::from(k);
    if fragment {
        if slot < MAX_OUTS * 4 {
            if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
                let old = out[slot % 4];
                let next = if all_active {
                    value
                } else {
                    Lane16::select(*active, value, old)
                };
                out[slot % 4] = next;
            }
        }
    } else if let Some(v_out) = outs.vert.as_mut() {
        if let Some(out) = v_out.get_mut(slot) {
            *out = value;
        }
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vec_store_output_checked(
    regs: &mut [Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    src: u16,
    slot: u16,
    count: u8,
) {
    let src_slot = u32::from(src) | (u32::from(slot) << 16);
    let flags = (if all_active { 0x100 } else { 0 }) | (if fragment { 0x200 } else { 0 });
    for k in 0..u16::from(count) {
        vec_store_output_step(regs, outs, active, flags | u32::from(k), src_slot);
    }
}

/// Every cold op the fast bytecode escapes to `Tag::Slow` for. One non-generic body shared by
/// both interpreters keeps `wasm-opt -O3` from folding it back into the hot dispatch loop.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_slow_op(
    regs: &mut [Lane16],
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    op: Op,
) {
    let mut regs = SliceRegs(regs);
    match op {
        Op::LoadBuiltin { dst, id } => {
            if let Some(v) = ctx.builtins.get(usize::from(id)) {
                if let Some(slot) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                    *slot = *v;
                }
            } else if let Some(slot) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                *slot = Lane16::zero();
            }
        }
        Op::LoadInput { dst, slot } => {
            if let Some(v) = ctx.inputs.get(usize::from(slot)) {
                if let Some(out) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                    *out = *v;
                }
            } else if let Some(out) = regs.as_mut_slice().get_mut(usize::from(dst)) {
                *out = Lane16::zero();
            }
        }
        Op::StoreOutput { slot, src } => {
            let value = regs.rd(src);
            if fragment {
                let slot = slot as usize;
                if slot < MAX_OUTS * 4 {
                    if let Some(out) = outs.frag.as_mut().and_then(|out| out.get_mut(slot / 4)) {
                        let old = out[slot % 4];
                        let next = if all_active {
                            value
                        } else {
                            Lane16::select(*active, value, old)
                        };
                        out[slot % 4] = next;
                    }
                }
            } else if let Some(v_out) = outs.vert.as_mut() {
                if let Some(slot) = v_out.get_mut(slot as usize) {
                    *slot = value;
                }
            }
        }
        Op::VecLoadInput { dst, slot, count } => {
            if !vec_load_input(regs.as_mut_slice(), ctx.inputs, dst, slot, count) {
                vec_load_input_checked(regs.as_mut_slice(), ctx.inputs, dst, slot, count);
            }
        }
        Op::VecStoreOutput { src, slot, count } => {
            if !vec_store_output(
                regs.as_mut_slice(),
                outs,
                active,
                all_active,
                fragment,
                src,
                slot,
                count,
            ) {
                vec_store_output_checked(
                    regs.as_mut_slice(),
                    outs,
                    active,
                    all_active,
                    fragment,
                    src,
                    slot,
                    count,
                );
            }
        }
        Op::LoadUniformIndexed { .. } | Op::LoadRegIndexed { .. } | Op::StoreRegIndexed { .. } => {
            exec_indexed(regs.as_mut_slice(), ctx, active, op);
        }
        Op::Mod { .. }
        | Op::FloorMod { .. }
        | Op::Cross3 { .. }
        | Op::Smoothstep { .. }
        | Op::Reflect3 { .. }
        | Op::Sign { .. }
        | Op::Trunc { .. }
        | Op::Ceil { .. }
        | Op::Round { .. }
        | Op::DfDx { .. }
        | Op::DfDy { .. }
        | Op::Fwidth { .. } => exec_rare_math(regs.as_mut_slice(), op, ctx.deriv_scale),
        Op::BitBin { op: bit, dst, a, b } => {
            exec_bit_bin(regs.as_mut_slice(), bit as u8, dst, a, b);
        }
        Op::BitUn { dst, op: bit, src } => {
            exec_bit_un(regs.as_mut_slice(), bit, dst, src);
        }
        Op::BitfieldExtract { .. } | Op::BitfieldInsert { .. } => {
            exec_bitfield(regs.as_mut_slice(), op);
        }
        Op::BitCast { dst, src, kind } => {
            let v = regs.rd(src);
            regs.wr(dst, Lane16::map1(v, |l| bit_cast_lane(l, kind)));
        }
        Op::Sin { .. }
        | Op::Cos { .. }
        | Op::Tan { .. }
        | Op::Asin { .. }
        | Op::Acos { .. }
        | Op::Atan { .. }
        | Op::Sinh { .. }
        | Op::Cosh { .. }
        | Op::Tanh { .. }
        | Op::Exp { .. }
        | Op::Exp2 { .. }
        | Op::Log { .. }
        | Op::Log2 { .. } => {
            if let Some((code, dst, src)) = unary_parts(op) {
                exec_unary_transcendental(&mut regs, code, dst, src, active);
            }
        }
        Op::SinCos {
            dst_sin,
            dst_cos,
            src,
        } => {
            exec_sincos(&mut regs, dst_sin, dst_cos, src, active);
        }
        Op::Pow { dst, a, b } => exec_binary_transcendental(&mut regs, dst, a, b, true, active),
        Op::Atan2 { dst, y, x } => exec_binary_transcendental(&mut regs, dst, y, x, false, active),
        Op::Sample2D { .. }
        | Op::Sample2DLod { .. }
        | Op::SampleCube { .. }
        | Op::TexelFetch2D { .. }
        | Op::TextureSize2D { .. }
        | Op::SampleCubeLod { .. }
        | Op::Sample2DShadow { .. }
        | Op::Sample2DArray { .. }
        | Op::Sample2DArrayLod { .. }
        | Op::Sample3D { .. }
        | Op::Sample3DLod { .. }
        | Op::TexelFetch2DArray { .. }
        | Op::TexelFetch3D { .. }
        | Op::TextureSize3D { .. } => exec_sample(regs.as_mut_slice(), ctx, active, op),
        _ => {}
    }
}

/// Recomputes the live mask after an op installs `next` on top of the mask stack.
#[inline(always)]
fn activate(next: Lane16, retired: Lane16, all_alive: bool) -> Lane16 {
    if all_alive {
        next
    } else {
        next.andnot(retired)
    }
}

/// Loop entry, `else`, and early-exit control flow, outlined: each runs once per block, not
/// per lane op. Returns the jump target, `sp` and `all_active` packed into one `u64` (`u32::MAX`
/// target means no branch), so the caller keeps no address-taken flow locals.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_loop_ctl(
    regs: &mut [Lane16],
    op: &Op,
    masks: &mut LaneMasks,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut sp_val = sp;
    let mut all_active = all_active;
    let target = match *op {
        Op::LoopPush { cond, exit } => {
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(rd(regs, cond)));
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(u32::from(exit))
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::LoopLt { a, b, exit } => {
            let next = st(&masks.stack, sp_val).and(rd(regs, a).lt(rd(regs, b)));
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(u32::from(exit))
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::MaskElse { skip } => {
            if sp_val > 0 {
                let flipped = st(&masks.stack, sp_val - 1).andnot(st(&masks.stack, sp_val));
                st_set(&mut masks.stack, sp_val, flipped);
                let next_active = activate(flipped, masks.retired, all_alive);
                all_active = next_active.mask_all();
                masks.active = next_active;
                if next_active.mask_any() {
                    None
                } else {
                    Some(u32::from(skip))
                }
            } else {
                None
            }
        }
        Op::ExitIf { cond, flag, skip } => {
            let leaving = masks.active.and(mask_from_nonzero(rd(regs, cond)));
            let still = rd(regs, flag).andnot(leaving);
            wr(regs, flag, still);
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(u32::from(skip))
            }
        }
        Op::ExitIfCmp {
            op,
            a,
            b,
            flag,
            skip,
        } => {
            let leaving = masks.active.and(cmp_mask(op, rd(regs, a), rd(regs, b)));
            let still = rd(regs, flag).andnot(leaving);
            wr(regs, flag, still);
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(still));
            let next_active = activate(next, masks.retired, all_alive);
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            all_active = next_active.mask_all();
            masks.active = next_active;
            if next_active.mask_any() {
                None
            } else {
                Some(u32::from(skip))
            }
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp_val as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// `MaskPush`, `IfCmp`, `MaskPop`, `EndIfExit`, `LoopLtAnd` and `LoopEnd`: the mask-stack ops,
/// outlined so the wide interpreter keeps no lane temporaries or address-taken flow locals.
/// Returns the jump target, `sp` and `all_active` packed into one `u64` (`u32::MAX` target means
/// fall through).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_mask_ctl(
    regs: &mut [Lane16],
    op: &Op,
    masks: &mut LaneMasks,
    sp: usize,
    all_alive: bool,
    all_active: bool,
) -> u64 {
    let mut sp_val = sp;
    let mut all_active = all_active;
    let target = match *op {
        Op::MaskPush { cond, skip } => {
            let next = st(&masks.stack, sp_val).and(mask_from_nonzero(rd(regs, cond)));
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(u32::from(skip))
            }
        }
        Op::IfCmp {
            op: cmp,
            a,
            b,
            skip,
        } => {
            let next = st(&masks.stack, sp_val).and(cmp_mask(cmp, rd(regs, a), rd(regs, b)));
            push_depth(&mut sp_val);
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(u32::from(skip))
            }
        }
        Op::MaskPop => {
            if sp_val > 0 {
                sp_val -= 1;
                let parent = st(&masks.stack, sp_val);
                let active = activate(parent, masks.retired, all_alive);
                all_active = active.mask_all();
                masks.active = active;
            }
            None
        }
        Op::EndIfExit { flag, skip } => {
            let active = masks.active;
            let still = rd(regs, flag).andnot(active);
            wr(regs, flag, still);
            let parent = st(&masks.stack, sp_val.saturating_sub(1));
            let next = parent.and(mask_from_nonzero(still));
            st_set(&mut masks.stack, sp_val, next);
            let active = activate(next, masks.retired, all_alive);
            all_active = active.mask_all();
            masks.active = active;
            if active.mask_any() {
                None
            } else {
                Some(u32::from(skip))
            }
        }
        Op::LoopLtAnd { a, b, flag, exit } => {
            let cond = rd(regs, a)
                .lt(rd(regs, b))
                .and(mask_from_nonzero(rd(regs, flag)));
            let next = st(&masks.stack, sp_val).and(cond);
            let next_active = activate(next, masks.retired, all_alive);
            if !next_active.mask_any() {
                Some(u32::from(exit))
            } else {
                push_depth(&mut sp_val);
                st_set(&mut masks.stack, sp_val, next);
                all_active = next_active.mask_all();
                masks.active = next_active;
                None
            }
        }
        Op::LoopEnd { target } => {
            if sp_val > 0 {
                sp_val -= 1;
                let parent = st(&masks.stack, sp_val);
                let active = activate(parent, masks.retired, all_alive);
                all_active = active.mask_all();
                masks.active = active;
            }
            Some(u32::from(target))
        }
        _ => None,
    };
    let target = target.unwrap_or(u32::MAX);
    u64::from(target) | ((sp_val as u64 & 0xFF) << 32) | (u64::from(all_active) << 40)
}

/// Rare math and derivative ops, outlined for the same reason as the transcendentals.
#[cold]
#[inline(never)]
fn exec_rare_math(regs: &mut [Lane16], op: Op, deriv_scale: f32) {
    match op {
        Op::Mod { dst, a, b } => {
            let (av, bv) = (rd(regs, a), rd(regs, b));
            wr(regs, dst, av.sub(bv.mul(av.div(bv).trunc())));
        }
        Op::FloorMod { dst, a, b } => {
            let (av, bv) = (rd(regs, a), rd(regs, b));
            wr(regs, dst, av.sub(bv.mul(av.div(bv).floor())));
        }
        Op::Cross3 { dst, a, b } => cross3_lanes(regs, dst, a, b),
        Op::Smoothstep {
            dst,
            x,
            e0,
            e1,
            count,
            flags,
        } => {
            smoothstep_lanes(regs, dst, x, e0, e1, count, flags);
        }
        Op::Reflect3 { dst, i, n } => reflect3_lanes(regs, dst, i, n),
        Op::Sign { dst, src } => wr(regs, dst, rd(regs, src).sign()),
        Op::Trunc { dst, src } => wr(regs, dst, rd(regs, src).trunc()),
        Op::Ceil { dst, src } => wr(regs, dst, rd(regs, src).ceil()),
        Op::Round { dst, src } => wr(regs, dst, rd(regs, src).round()),
        Op::DfDx { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).dfdx(), deriv_scale)),
        Op::DfDy { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).dfdy(), deriv_scale)),
        Op::Fwidth { dst, src } => wr(regs, dst, scale_deriv(rd(regs, src).fwidth(), deriv_scale)),
        _ => {}
    }
}

/// Adjacent lanes of a `4x4` super-quad are two pixels apart, so their difference is twice
/// the per-pixel derivative; `0.5` halves it back and the tight packings keep `1.0`.
#[inline(always)]
fn scale_deriv(v: Lane16, deriv_scale: f32) -> Lane16 {
    if deriv_scale == 1.0 {
        v
    } else {
        v.mul(Lane16::splat_f32(deriv_scale))
    }
}

/// Lane state a cold helper hands back, so `run` never takes `&mut` of the live/retired masks:
/// an address-taken local would be initialized on the shadow stack per call.
struct LaneUpdate {
    retired: Lane16,
    discarded: Lane16,
    active: Lane16,
    all_alive: bool,
    all_active: bool,
}

/// Reads one 2x2 quad from a saturating register file.
#[inline(always)]
fn rd_lane4(regs: &[Lane16], i: u16, q: usize) -> Lane4 {
    regs.get(usize::from(i))
        .map_or_else(Lane4::zero, |v| v.0[q])
}

/// Writes one 2x2 quad, ignoring an out-of-range register.
#[inline(always)]
fn wr_lane4(regs: &mut [Lane16], i: u16, q: usize, v: Lane4) {
    if let Some(slot) = regs.get_mut(usize::from(i)) {
        slot.0[q] = v;
    }
}

/// `cross(a, b)` over three contiguous registers, one quad at a time so no vectors spill.
#[inline(never)]
fn cross3_lanes(regs: &mut [Lane16], dst: u16, a: u16, b: u16) {
    let (a0_i, a1_i, a2_i) = (a, a.wrapping_add(1), a.wrapping_add(2));
    let (b0_i, b1_i, b2_i) = (b, b.wrapping_add(1), b.wrapping_add(2));
    let (d0_i, d1_i, d2_i) = (dst, dst.wrapping_add(1), dst.wrapping_add(2));
    for_quads!(q, {
        let (a0, a1, a2) = (
            rd_lane4(regs, a0_i, q),
            rd_lane4(regs, a1_i, q),
            rd_lane4(regs, a2_i, q),
        );
        let (b0, b1, b2) = (
            rd_lane4(regs, b0_i, q),
            rd_lane4(regs, b1_i, q),
            rd_lane4(regs, b2_i, q),
        );
        let o0 = a1.mul(b2).sub(a2.mul(b1));
        let o1 = a2.mul(b0).sub(a0.mul(b2));
        let o2 = a0.mul(b1).sub(a1.mul(b0));
        wr_lane4(regs, d0_i, q, o0);
        wr_lane4(regs, d1_i, q, o1);
        wr_lane4(regs, d2_i, q, o2);
    });
}

/// `reflect(i, n)` for two contiguous vec3s: `i - 2 * dot(n, i) * n`, `dot3`'s exact order.
#[inline(never)]
fn reflect3_lanes(regs: &mut [Lane16], dst: u16, i: u16, n: u16) {
    let (i0_i, i1_i, i2_i) = (i, i.wrapping_add(1), i.wrapping_add(2));
    let (n0_i, n1_i, n2_i) = (n, n.wrapping_add(1), n.wrapping_add(2));
    let (d0_i, d1_i, d2_i) = (dst, dst.wrapping_add(1), dst.wrapping_add(2));
    for_quads!(q, {
        let (i0, i1, i2) = (
            rd_lane4(regs, i0_i, q),
            rd_lane4(regs, i1_i, q),
            rd_lane4(regs, i2_i, q),
        );
        let (n0, n1, n2) = (
            rd_lane4(regs, n0_i, q),
            rd_lane4(regs, n1_i, q),
            rd_lane4(regs, n2_i, q),
        );
        let s = Lane4::splat_f32(2.0).mul(n0.mul(i0).add(n1.mul(i1)).add(n2.mul(i2)));
        let o0 = i0.sub(s.mul(n0));
        let o1 = i1.sub(s.mul(n1));
        let o2 = i2.sub(s.mul(n2));
        wr_lane4(regs, d0_i, q, o0);
        wr_lane4(regs, d1_i, q, o1);
        wr_lane4(regs, d2_i, q, o2);
    });
}

enum LaneSrcIter<'a> {
    Fixed(core::iter::Take<core::iter::Repeat<&'a Lane16>>),
    Seq(core::slice::Iter<'a, Lane16>),
}

impl<'a> Iterator for LaneSrcIter<'a> {
    type Item = &'a Lane16;

    fn next(&mut self) -> Option<&'a Lane16> {
        match self {
            Self::Fixed(it) => it.next(),
            Self::Seq(it) => it.next(),
        }
    }
}

#[inline(never)]
fn smoothstep_one(d: &mut Lane16, x: &Lane16, e0: &Lane16, e1: &Lane16, precomputed: bool) {
    for_quads!(q, {
        let num = x.0[q].sub(e0.0[q]);
        let raw = if precomputed {
            num.mul(e1.0[q])
        } else {
            num.div(e1.0[q].sub(e0.0[q]))
        };
        let t = raw.max(Lane4::splat_f32(0.0)).min(Lane4::splat_f32(1.0));
        let two = Lane4::splat_f32(2.0);
        let three = Lane4::splat_f32(3.0);
        d.0[q] = t.mul(t).mul(three.sub(two.mul(t)));
    });
}

/// `smoothstep` over `count` lanes; `flags` bit 3 marks `e1` as a precomputed `1 / den`.
#[inline(never)]
fn smoothstep_lanes(regs: &mut [Lane16], dst: u16, x: u16, e0: u16, e1: u16, count: u8, flags: u8) {
    if try_smoothstep(regs, dst, x, e0, e1, count, flags).is_none() {
        smoothstep_lanes_checked(regs, dst, x, e0, e1, count, flags);
    }
}

#[inline(always)]
fn try_smoothstep(
    regs: &mut [Lane16],
    dst: u16,
    x: u16,
    e0: u16,
    e1: u16,
    count: u8,
    flags: u8,
) -> Option<()> {
    let count_i = usize::from(count);
    if count_i == 0 {
        return Some(());
    }
    let split = DstSplit::new(regs, dst, count_i)?;
    let fixed_x = flags & 0b100 != 0;
    let fixed_e0 = flags & 0b1 != 0;
    let fixed_e1 = flags & 0b10 != 0;
    let precomputed = flags & 0b1000 != 0;
    let x_len = if fixed_x { 1 } else { count_i };
    let e0_len = if fixed_e0 { 1 } else { count_i };
    let e1_len = if fixed_e1 { 1 } else { count_i };
    let x_slice = split.pick(usize::from(x), x_len)?;
    let e0_slice = split.pick(usize::from(e0), e0_len)?;
    let e1_slice = split.pick(usize::from(e1), e1_len)?;
    let x_iter = if fixed_x {
        LaneSrcIter::Fixed(core::iter::repeat(x_slice.first()?).take(count_i))
    } else {
        LaneSrcIter::Seq(x_slice.iter())
    };
    let e0_iter = if fixed_e0 {
        LaneSrcIter::Fixed(core::iter::repeat(e0_slice.first()?).take(count_i))
    } else {
        LaneSrcIter::Seq(e0_slice.iter())
    };
    let e1_iter = if fixed_e1 {
        LaneSrcIter::Fixed(core::iter::repeat(e1_slice.first()?).take(count_i))
    } else {
        LaneSrcIter::Seq(e1_slice.iter())
    };
    let dst_win = split.dst;
    for (((xr, e0r), e1r), d) in x_iter.zip(e0_iter).zip(e1_iter).zip(dst_win.iter_mut()) {
        smoothstep_one(d, xr, e0r, e1r, precomputed);
    }
    Some(())
}

/// One register of the checked smoothstep loop; the caller's loop keeps no vector across its
/// stack check.
#[inline(never)]
fn smoothstep_step(regs: &mut [Lane16], dst: u16, x: u16, e0: u16, e1: u16, k: u16, flags: u8) {
    let precomputed = flags & 0b1000 != 0;
    let xv = rd(
        regs,
        if flags & 0b100 != 0 {
            x
        } else {
            x.wrapping_add(k)
        },
    );
    let e0v = rd(
        regs,
        if flags & 0b1 != 0 {
            e0
        } else {
            e0.wrapping_add(k)
        },
    );
    let e1v = rd(
        regs,
        if flags & 0b10 != 0 {
            e1
        } else {
            e1.wrapping_add(k)
        },
    );
    let num = xv.sub(e0v);
    let raw = if precomputed {
        num.mul(e1v)
    } else {
        num.div(e1v.sub(e0v))
    };
    let t = raw.max(Lane16::splat_f32(0.0)).min(Lane16::splat_f32(1.0));
    let two = Lane16::splat_f32(2.0);
    let three = Lane16::splat_f32(3.0);
    wr(
        regs,
        dst.wrapping_add(k),
        t.mul(t).mul(three.sub(two.mul(t))),
    );
}

#[cold]
#[inline(never)]
fn smoothstep_lanes_checked(
    regs: &mut [Lane16],
    dst: u16,
    x: u16,
    e0: u16,
    e1: u16,
    count: u8,
    flags: u8,
) {
    for k in 0..u16::from(count) {
        smoothstep_step(regs, dst, x, e0, e1, k, flags);
    }
}

#[cold]
#[inline(never)]
fn exec_discard(
    mask_stack: &mut [Lane16; MASK_STACK_DEPTH],
    sp: usize,
    retired: Lane16,
    discarded: Lane16,
    active: Lane16,
) -> (LaneUpdate, bool) {
    let retired = retired.or(active);
    let discarded = discarded.or(active);
    let top = st(mask_stack, sp).andnot(active);
    st_set(mask_stack, sp, top);
    let active = top.andnot(retired);
    let all_active = active.mask_all();
    (
        LaneUpdate {
            retired,
            discarded,
            active,
            all_alive: false,
            all_active,
        },
        retired.mask_all(),
    )
}

/// Writes a partially active `return vec4` and retires the lanes that returned.
/// Cold: the all-lanes-active fragment return, and the vertex return, run inline in
/// `run_impl` because they end every batch of a uniform shader.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_divergent_return(
    regs: &[Lane16],
    mask_stack: &[Lane16; MASK_STACK_DEPTH],
    sp: usize,
    outs: &mut Outs<'_>,
    src: u16,
    retired: Lane16,
    discarded: Lane16,
    active: Lane16,
    all_alive: bool,
    all_active: bool,
) -> (LaneUpdate, bool) {
    if !active.mask_any() {
        return (
            LaneUpdate {
                retired,
                discarded,
                active,
                all_alive,
                all_active,
            },
            false,
        );
    }
    if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
        for (c, slot) in out.iter_mut().enumerate() {
            let v = rd(regs, src.wrapping_add(c as u16));
            *slot = Lane16::select(active, v, *slot);
        }
    }
    let retired = retired.or(active);
    let active = st(mask_stack, sp).andnot(retired);
    let all_active = active.mask_all();
    (
        LaneUpdate {
            retired,
            discarded,
            active,
            all_alive: false,
            all_active,
        },
        retired.mask_all(),
    )
}

/// Merges a `ReturnVec4`'s four color registers into the primary output for the active lanes,
/// keeping an inactive lane's earlier value. Cold: one call ends a batch.
#[cold]
#[inline(never)]
fn merge_frag_return(outs: &mut Outs<'_>, regs: &[Lane16], src: u16, active: &Lane16) {
    if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
        for (c, slot) in out.iter_mut().enumerate() {
            *slot = Lane16::select(*active, rd(regs, src.wrapping_add(c as u16)), *slot);
        }
    }
}

/// Lane state an exit hands back to the wide interpreter; the new masks are written in place.
struct ExitState {
    all_alive: bool,
    all_active: bool,
    stop: bool,
}

/// Slow-path `discard`: updates the live masks in place so the wide interpreter keeps no
/// address-taken `Lane16` locals.
#[cold]
#[inline(never)]
fn discard_slow(masks: &mut LaneMasks, sp: usize) -> ExitState {
    let active = masks.active;
    let retired = masks.retired.or(active);
    let discarded = masks.discarded.or(active);
    let top = st(&masks.stack, sp).andnot(active);
    st_set(&mut masks.stack, sp, top);
    let active = top.andnot(retired);
    masks.retired = retired;
    masks.discarded = discarded;
    masks.active = active;
    ExitState {
        all_alive: false,
        all_active: active.mask_all(),
        stop: retired.mask_all(),
    }
}

/// Slow-path `return vec4`: uniform fragment returns, the masked fragment exit, and the vertex
/// output copy, all with the lane masks updated in place.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_return_slow(
    regs: &mut [Lane16],
    masks: &mut LaneMasks,
    outs: &mut Outs<'_>,
    src: u16,
    sp: usize,
    fragment: bool,
    all_alive: bool,
    all_active: bool,
) -> ExitState {
    if fragment && all_active {
        if let Some(row) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
            row[0] = rd(regs, src);
            row[1] = rd(regs, src.wrapping_add(1));
            row[2] = rd(regs, src.wrapping_add(2));
            row[3] = rd(regs, src.wrapping_add(3));
        }
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    // At mask depth 0 the active mask is the still-live mask, so every remaining lane returns
    // together; the packed interpreter merges that case the same way.
    if fragment && sp == 0 && masks.retired.or(masks.active).mask_all() {
        merge_frag_return(outs, regs, src, &masks.active);
        return ExitState {
            all_alive,
            all_active,
            stop: true,
        };
    }
    if fragment {
        let active = masks.active;
        if !active.mask_any() {
            return ExitState {
                all_alive,
                all_active,
                stop: false,
            };
        }
        if let Some(out) = outs.frag.as_mut().and_then(|o| o.first_mut()) {
            for (c, slot) in out.iter_mut().enumerate() {
                let v = rd(regs, src.wrapping_add(c as u16));
                *slot = Lane16::select(active, v, *slot);
            }
        }
        let retired = masks.retired.or(active);
        let active = st(&masks.stack, sp).andnot(retired);
        let all_active = active.mask_all();
        masks.retired = retired;
        masks.active = active;
        return ExitState {
            all_alive: false,
            all_active,
            stop: retired.mask_all(),
        };
    }
    if let Some(v_out) = outs.vert.as_mut() {
        for (c, slot) in v_out.iter_mut().take(4).enumerate() {
            *slot = rd(regs, src.wrapping_add(c as u16));
        }
    }
    ExitState {
        all_alive,
        all_active,
        stop: true,
    }
}

/// Scalar ALU and comparison ops of the wide interpreter, outlined so `run_slow` keeps no lane
/// values in its frame.
#[inline(never)]
fn exec_alu_slow(regs: &mut [Lane16], op: &Op, const_pool: &[u32]) {
    match *op {
        Op::Mov { dst, src } => {
            let v = rd(regs, src);
            wr(regs, dst, v);
        }
        Op::LoadConst { dst, idx } => {
            let bits = const_pool.get(idx as usize).copied().unwrap_or(0);
            wr(regs, dst, Lane16::splat_f32(f32::from_bits(bits)));
        }
        Op::Add { dst, a, b } => {
            let v = rd(regs, a).add(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Sub { dst, a, b } => {
            let v = rd(regs, a).sub(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Mul { dst, a, b } => {
            let v = rd(regs, a).mul(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::MulAdd { dst, a, b, c } => {
            let v = rd(regs, a).mul_add(rd(regs, b), rd(regs, c));
            wr(regs, dst, v);
        }
        Op::Div { dst, a, b } => {
            let v = rd(regs, a).div(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Neg { dst, src } => {
            let v = rd(regs, src).neg();
            wr(regs, dst, v);
        }
        Op::Lt { dst, a, b } => {
            let v = rd(regs, a).lt(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Le { dst, a, b } => {
            let v = rd(regs, a).le(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Gt { dst, a, b } => {
            let v = rd(regs, a).gt(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Ge { dst, a, b } => {
            let v = rd(regs, a).ge(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Step { dst, edge, x } => {
            let v = rd(regs, x).ge(rd(regs, edge)).and(Lane16::splat_f32(1.0));
            wr(regs, dst, v);
        }
        Op::Eq { dst, a, b } => {
            let v = rd(regs, a).eq(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Ne { dst, a, b } => {
            let v = rd(regs, a).ne(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::And { dst, a, b } => {
            let v = rd(regs, a).and(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Or { dst, a, b } => {
            let v = rd(regs, a).or(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Not { dst, src } => {
            let v = rd(regs, src).eq(Lane16::zero());
            wr(regs, dst, v);
        }
        Op::Select { dst, cond, t, f } => {
            let v = Lane16::select(mask_from_nonzero(rd(regs, cond)), rd(regs, t), rd(regs, f));
            wr(regs, dst, v);
        }
        Op::Sqrt { dst, src } => {
            let v = rd(regs, src).sqrt();
            wr(regs, dst, v);
        }
        Op::Rsqrt { dst, src } => {
            let v = rd(regs, src).rsqrt();
            wr(regs, dst, v);
        }
        Op::Abs { dst, src } => {
            let v = rd(regs, src).abs();
            wr(regs, dst, v);
        }
        Op::Floor { dst, src } => {
            let v = rd(regs, src).floor();
            wr(regs, dst, v);
        }
        Op::Fract { dst, src } => {
            let v = rd(regs, src).fract();
            wr(regs, dst, v);
        }
        Op::Min { dst, a, b } => {
            let v = rd(regs, a).min(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Max { dst, a, b } => {
            let v = rd(regs, a).max(rd(regs, b));
            wr(regs, dst, v);
        }
        Op::Clamp { dst, x, lo, hi } => {
            let v = rd(regs, x).max(rd(regs, lo)).min(rd(regs, hi));
            wr(regs, dst, v);
        }
        _ => {}
    }
}

/// `dot3` and `normalize(vec3)` of the wide interpreter, one `Lane4` per quad so the wide
/// live sets stay within the XMM registers.
#[inline(never)]
fn dot3_slow(regs: &mut [Lane16], dst: u16, a: u16, b: u16) {
    for_quads!(q, {
        let q = q as u8;
        let (a0, a1, a2) = (
            get_q4(regs, a, q),
            get_q4(regs, a + 1, q),
            get_q4(regs, a + 2, q),
        );
        let (b0, b1, b2) = (
            get_q4(regs, b, q),
            get_q4(regs, b + 1, q),
            get_q4(regs, b + 2, q),
        );
        let v = a0.mul(b0).add(a1.mul(b1)).add(a2.mul(b2));
        set_q4(regs, dst, q, v);
    });
}

#[inline(never)]
fn norm3_slow(regs: &mut [Lane16], dst: u16, src: u16) {
    for_quads!(q, {
        let q = q as u8;
        let (x, y, z) = (
            get_q4(regs, src, q),
            get_q4(regs, src + 1, q),
            get_q4(regs, src + 2, q),
        );
        let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
        let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
        set_q4(regs, dst, q, x.mul(inv));
        set_q4(regs, dst + 1, q, y.mul(inv));
        set_q4(regs, dst + 2, q, z.mul(inv));
    });
}

/// Dispatches to the fixed-capacity fast path when the verified register count fits it.
/// `ops` empty means the shader's own lowered stream is self-contained, so no wide op is needed.
/// Inlined into every stage entry point, so `fast_op::run` keeps several call sites and
/// `wasm-opt -O3` cannot fold the whole interpreter into a single caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn run(
    regs: &mut [Lane16],
    num_regs: usize,
    masks: &mut LaneMasks,
    fast_ops: Option<&[FastOp]>,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    if num_regs <= FAST_REG_CAP {
        if let Some(fast) = fast_ops {
            if ops.is_empty() || fast.len() == ops.len() {
                if let Some(prefix) = regs.get_mut(..FAST_REG_CAP) {
                    if let Ok(fixed) = <&mut [Lane16; FAST_REG_CAP]>::try_from(prefix) {
                        return fast_op::run(
                            fast,
                            ops,
                            FastRegs(fixed),
                            masks,
                            ctx,
                            outs,
                            active_in,
                        );
                    }
                }
            }
        }
    }
    let len = num_regs.min(regs.len());
    run_slow(
        SliceRegs(&mut regs[..len]),
        masks,
        ctx,
        outs,
        ops,
        active_in,
    )
}

/// Cold fallback for the rare shader that needs more than `FAST_REG_CAP` registers.
#[cold]
#[inline(never)]
fn run_slow(
    regs: SliceRegs<'_>,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    run_impl(regs, masks, ctx, outs, ops, active_in)
}

#[inline(always)]
#[allow(clippy::too_many_lines)]
fn run_impl<R: RegFile>(
    mut regs: R,
    masks: &mut LaneMasks,
    ctx: &Ctx<'_>,
    outs: &mut Outs<'_>,
    ops: &[Op],
    active_in: Lane16,
) -> Lane16 {
    let fragment = ctx.fragment;
    let mut sp = 0usize;
    st_set(&mut masks.stack, 0, active_in);
    masks.active = active_in;
    masks.retired = Lane16::zero();
    masks.discarded = Lane16::zero();
    let mut all_alive = true;
    let mut all_active = active_in.mask_all();
    let mut pc = 0usize;
    let mut back_jumps = 0u32;

    while let Some(op) = ops.get(pc) {
        match *op {
            // The two 16-wide lookups share the packed interpreter's outlined bodies. The extra
            // call site is what keeps `wasm-opt -O3` from folding them into `fast_op::run`.
            Op::Sample2DLod {
                dst,
                sampler,
                u,
                v,
                lod,
            } => {
                exec_sample_lod_fast(
                    regs.as_mut_slice(),
                    ctx,
                    &masks.active,
                    all_active,
                    dst,
                    u,
                    v,
                    sampler,
                    lod,
                );
            }
            Op::TexelFetch2D {
                dst,
                sampler,
                x,
                y,
                lod,
            } => {
                exec_texel_fetch_fast(
                    regs.as_mut_slice(),
                    ctx,
                    &masks.active,
                    all_active,
                    dst,
                    x,
                    y,
                    sampler,
                    lod,
                );
            }
            // Every cold op shares one out-of-line handler with the fast path, which keeps that
            // handler on two call sites so `wasm-opt -O3` cannot fold it into `fast_op::run`.
            Op::LoadBuiltin { .. }
            | Op::LoadInput { .. }
            | Op::StoreOutput { .. }
            | Op::VecLoadInput { .. }
            | Op::VecStoreOutput { .. }
            | Op::LoadUniformIndexed { .. }
            | Op::LoadRegIndexed { .. }
            | Op::StoreRegIndexed { .. }
            | Op::Mod { .. }
            | Op::FloorMod { .. }
            | Op::Cross3 { .. }
            | Op::Smoothstep { .. }
            | Op::Reflect3 { .. }
            | Op::Sign { .. }
            | Op::Trunc { .. }
            | Op::Ceil { .. }
            | Op::Round { .. }
            | Op::DfDx { .. }
            | Op::DfDy { .. }
            | Op::Fwidth { .. }
            | Op::BitBin { .. }
            | Op::BitCast { .. }
            | Op::Sin { .. }
            | Op::Cos { .. }
            | Op::Tan { .. }
            | Op::Asin { .. }
            | Op::Acos { .. }
            | Op::Atan { .. }
            | Op::Sinh { .. }
            | Op::Cosh { .. }
            | Op::Tanh { .. }
            | Op::SinCos { .. }
            | Op::Exp { .. }
            | Op::Exp2 { .. }
            | Op::Log { .. }
            | Op::Log2 { .. }
            | Op::Pow { .. }
            | Op::Atan2 { .. }
            | Op::Sample2D { .. }
            | Op::SampleCube { .. }
            | Op::TextureSize2D { .. }
            | Op::SampleCubeLod { .. }
            | Op::Sample2DShadow { .. }
            | Op::Sample2DArray { .. }
            | Op::Sample2DArrayLod { .. }
            | Op::Sample3D { .. }
            | Op::Sample3DLod { .. }
            | Op::TexelFetch2DArray { .. }
            | Op::TexelFetch3D { .. }
            | Op::TextureSize3D { .. }
            | Op::BitUn { .. }
            | Op::BitfieldExtract { .. }
            | Op::BitfieldInsert { .. } => {
                exec_slow_op(
                    regs.as_mut_slice(),
                    ctx,
                    outs,
                    &masks.active,
                    all_active,
                    fragment,
                    *op,
                );
            }
            Op::Mov { .. }
            | Op::LoadConst { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::MulAdd { .. }
            | Op::Div { .. }
            | Op::Neg { .. }
            | Op::Lt { .. }
            | Op::Le { .. }
            | Op::Gt { .. }
            | Op::Ge { .. }
            | Op::Step { .. }
            | Op::Eq { .. }
            | Op::Ne { .. }
            | Op::And { .. }
            | Op::Or { .. }
            | Op::Not { .. }
            | Op::Select { .. }
            | Op::Sqrt { .. }
            | Op::Rsqrt { .. }
            | Op::Abs { .. }
            | Op::Floor { .. }
            | Op::Fract { .. }
            | Op::Min { .. }
            | Op::Max { .. }
            | Op::Clamp { .. } => {
                exec_alu_slow(regs.as_mut_slice(), op, ctx.const_pool);
            }
            Op::Dot3 { dst, a, b } => {
                dot3_slow(regs.as_mut_slice(), dst, a, b);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                count,
                cmp,
            } => {
                exec_arg_dot3_general(
                    regs.as_mut_slice(),
                    &masks.active,
                    dst,
                    dir,
                    base,
                    score,
                    count,
                    cmp,
                );
            }
            Op::ReduceDot3 {
                dst,
                dir,
                base,
                count,
                is_min,
            } => {
                exec_reduce_dot3(
                    regs.as_mut_slice(),
                    &masks.active,
                    dst,
                    dir,
                    base,
                    count,
                    is_min,
                );
            }
            Op::Norm3 { dst, src } => {
                norm3_slow(regs.as_mut_slice(), dst, src);
            }
            Op::VecMov { .. }
            | Op::VecMaskedMov { .. }
            | Op::VecBin { .. }
            | Op::VecBinS { .. }
            | Op::VecUn { .. }
            | Op::VecFmaddS { .. }
            | Op::VecMaskedFmaddS { .. }
            | Op::VecFmadd { .. }
            | Op::VecFmsubS { .. }
            | Op::VecSelect { .. }
            | Op::VecMixS { .. }
            | Op::VecClampS { .. } => {
                exec_vec_op(regs.as_mut_slice(), *op, &masks.active, all_active);
            }
            // The marker only speeds up the packed interpreter; the wide path runs the span's ops
            // in order on the next iterations, which is exactly what the span computes.
            Op::UniformSpan { .. } => {}
            Op::MaskedSub { .. }
            | Op::MaskedMul { .. }
            | Op::MaskedMulAdd { .. }
            | Op::MaskedMov { .. }
            | Op::MaskedAdd { .. }
            | Op::MaskedClearIf { .. } => {
                exec_masked_alu(regs.as_mut_slice(), *op, &masks.active, all_active);
            }
            Op::Jump { target } => {
                back_jumps += 1;
                if back_jumps >= MAX_BACK_JUMPS {
                    break;
                }
                pc = target as usize;
                continue;
            }
            Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::MaskElse { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. } => {
                let packed =
                    exec_loop_ctl(regs.as_mut_slice(), op, masks, sp, all_alive, all_active);
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                let target = packed as u32;
                if target != u32::MAX {
                    pc = target as usize;
                    continue;
                }
            }
            Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskPop
            | Op::EndIfExit { .. } => {
                let packed =
                    exec_mask_ctl(regs.as_mut_slice(), op, masks, sp, all_alive, all_active);
                sp = ((packed >> 32) & 0xFF) as usize;
                all_active = (packed >> 40) & 1 != 0;
                let target = packed as u32;
                if target != u32::MAX {
                    if matches!(op, Op::LoopEnd { .. }) {
                        back_jumps += 1;
                        if back_jumps >= MAX_BACK_JUMPS {
                            break;
                        }
                    }
                    pc = target as usize;
                    continue;
                }
            }
            Op::ReturnVec4 { src } => {
                let state = exec_return_slow(
                    regs.as_mut_slice(),
                    masks,
                    outs,
                    src,
                    sp,
                    fragment,
                    all_alive,
                    all_active,
                );
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
            Op::Discard => {
                let state = discard_slow(masks, sp);
                all_alive = state.all_alive;
                all_active = state.all_active;
                if state.stop {
                    break;
                }
            }
        }
        pc += 1;
    }
    Lane16::all_ones().andnot(masks.discarded)
}

#[inline(always)]
fn cmp_mask(op: CmpOp, a: Lane16, b: Lane16) -> Lane16 {
    match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    }
}

/// The same comparison over one 2x2 quad.
#[inline(always)]
fn cmp_mask4(op: CmpOp, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        CmpOp::Lt => a.lt(b),
        CmpOp::Le => a.le(b),
        CmpOp::Gt => a.gt(b),
        CmpOp::Ge => a.ge(b),
        CmpOp::Eq => a.eq(b),
        CmpOp::Ne => a.ne(b),
    }
}

/// Quad `q` of register `i` from the variable-length register file.
#[inline(always)]
fn get_q4(regs: &[Lane16], i: u16, q: u8) -> Lane4 {
    regs.get(i as usize)
        .map_or_else(Lane4::zero, |v| v.0[usize::from(q & 3)])
}

/// Writes quad `q` of register `i`, ignoring an out-of-range register.
#[inline(always)]
fn set_q4(regs: &mut [Lane16], i: u16, q: u8, v: Lane4) {
    if let Some(slot) = regs.get_mut(i as usize) {
        slot.0[usize::from(q & 3)] = v;
    }
}

struct Dot3Windows<'a, const N: usize> {
    dir: &'a [Lane16; 3],
    cands: &'a [[Lane16; 3]],
    score: Option<&'a Lane16>,
    dst: &'a mut [Lane16; N],
}

fn dot3_windows<'a, const N: usize>(
    regs: &'a mut [Lane16],
    dst: u16,
    dir: u16,
    base: u16,
    score: Option<u16>,
    blocks: usize,
) -> Option<Dot3Windows<'a, N>> {
    let dst_i = usize::from(dst);
    let dst_end = dst_i.checked_add(N)?;
    if dst_end > regs.len() || dst_end > 0x1_0000 {
        return None;
    }
    let dir_i = usize::from(dir);
    let dir_end = dir_i.checked_add(3)?;
    if dir_end > regs.len() || dir_end > 0x1_0000 {
        return None;
    }
    let base_i = usize::from(base);
    let cand_len = blocks.checked_mul(3)?;
    let base_end = base_i.checked_add(cand_len)?;
    if base_end > regs.len() || base_end > 0x1_0000 {
        return None;
    }
    let score_i = match score {
        Some(s) => {
            let i = usize::from(s);
            if i >= regs.len() {
                return None;
            }
            Some(i)
        }
        None => None,
    };
    let overlaps = |start: usize, len: usize| start < dst_end && dst_i < start + len;
    if overlaps(dir_i, 3) || overlaps(base_i, cand_len) {
        return None;
    }
    if let Some(i) = score_i {
        if dst_i <= i && i < dst_end {
            return None;
        }
    }
    let (head, rest) = regs.split_at_mut(dst_i);
    let head: &'a [Lane16] = head;
    let (dst_slice, tail) = rest.split_at_mut(N);
    let tail: &'a [Lane16] = tail;
    let dst = <&mut [Lane16; N]>::try_from(dst_slice).ok()?;
    let dir_slice = pick_side(head, tail, dst_i, N, dir_i, 3)?;
    let dir = <&[Lane16; 3]>::try_from(dir_slice).ok()?;
    let cand_slice = pick_side(head, tail, dst_i, N, base_i, cand_len)?;
    let cands = cand_slice.as_chunks::<3>().0;
    let score = match score_i {
        Some(i) => {
            let s = pick_side(head, tail, dst_i, N, i, 1)?;
            Some(<&[Lane16; 1]>::try_from(s).ok()?.first()?)
        }
        None => None,
    };
    Some(Dot3Windows {
        dir,
        cands,
        score,
        dst,
    })
}

/// One candidate of the arg-dot3 scan: updates the three destination quads in place and returns
/// the new best dot product. The `C` ABI returns `Lane4` in xmm1, so the caller's loop keeps
/// only GPR state across its stack check.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn arg_dot3_cand(
    dir: &[Lane16; 3],
    cand: &[Lane16; 3],
    dst: &mut [Lane16; 3],
    q_cmp: u32,
    best_lo: u64,
    best_hi: u64,
) -> Lane4 {
    let q = (q_cmp & 3) as usize;
    let cmp = (q_cmp >> 8) as u8;
    let (d0, d1, d2) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let (u, v, wv) = (cand[0].0[q], cand[1].0[q], cand[2].0[q]);
    let best = lane4_from_halves(best_lo, best_hi);
    let dot = d0.mul(u).add(d1.mul(v)).add(d2.mul(wv));
    let mask = cmp_mask4_code(cmp, dot, best);
    let next = Lane4::select(mask, dot, best);
    dst[0].0[q] = Lane4::select(mask, u, dst[0].0[q]);
    dst[1].0[q] = Lane4::select(mask, v, dst[1].0[q]);
    dst[2].0[q] = Lane4::select(mask, wv, dst[2].0[q]);
    next
}

/// `cmp_mask4` keyed by the `CmpOp` byte, for helpers that take scalar operands.
#[inline(always)]
fn cmp_mask4_code(op: u8, a: Lane4, b: Lane4) -> Lane4 {
    match op {
        0 => a.lt(b),
        1 => a.le(b),
        2 => a.gt(b),
        3 => a.ge(b),
        4 => a.eq(b),
        _ => a.ne(b),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_quad(
    dir: &[Lane16; 3],
    cands: &[[Lane16; 3]],
    score: Option<&Lane16>,
    dst: &mut [Lane16; 3],
    active: &Lane16,
    seeded: bool,
    cmp: CmpOp,
    qi: usize,
) {
    let q = qi & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let q_cmp = (q as u32) | (u32::from(cmp as u8) << 8);
    let (rest, best) = if seeded {
        let Some((seed, rest_slice)) = cands.split_first() else {
            return;
        };
        let (d0, d1, d2) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
        let (a0, a1, a2) = (seed[0].0[q], seed[1].0[q], seed[2].0[q]);
        dst[0].0[q] = a0;
        dst[1].0[q] = a1;
        dst[2].0[q] = a2;
        (rest_slice, d0.mul(a0).add(d1.mul(a1)).add(d2.mul(a2)))
    } else {
        let best = match score {
            Some(s) => s.0[q],
            None => Lane4::zero(),
        };
        (cands, best)
    };
    let (best_lo, best_hi) = lane4_halves(best);
    let (mut best_lo, mut best_hi) = (
        best_lo.rotate_left(BEST_HALF_ROT),
        best_hi.rotate_left(BEST_HALF_ROT),
    );
    for cand in rest {
        let next = arg_dot3_cand(
            dir,
            cand,
            dst,
            q_cmp,
            best_lo.rotate_right(BEST_HALF_ROT),
            best_hi.rotate_right(BEST_HALF_ROT),
        );
        let (lo, hi) = lane4_halves(next);
        best_lo = lo.rotate_left(BEST_HALF_ROT);
        best_hi = hi.rotate_left(BEST_HALF_ROT);
    }
}

/// Outlined `Op::ArgDot3` body for the rare seed/comparison forms: one `Lane4` per live quad,
/// so dead quads cost nothing and the loop needs no register spills. The seed and comparison are
/// hoisted out of the quad loop. `count == 4` self-seeded `Gt` stays in `fast_op`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_arg_dot3_general(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    score: u16,
    count: u8,
    cmp: CmpOp,
) {
    let seeded = score == SELF_SEED_SCORE;
    let blocks = if seeded {
        usize::from(count).max(1)
    } else {
        usize::from(count)
    };
    let score_reg = if seeded { None } else { Some(score) };
    if let Some(w) = dot3_windows::<3>(regs, dst, dir, base, score_reg, blocks) {
        let Dot3Windows {
            dir,
            cands,
            score,
            dst,
        } = w;
        for_quads!(q, {
            arg_dot3_quad(dir, cands, score, dst, active, seeded, cmp, q);
        });
        return;
    }
    exec_arg_dot3_checked(regs, active, dst, dir, base, score, count, cmp);
}

/// Scalar halves carry quad state across the checked-loop helpers in GPRs, so the loop's stack
/// check never spills XMM registers.
#[inline(always)]
fn lane4_from_halves(lo: u64, hi: u64) -> Lane4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        Lane4(core::arch::wasm32::i64x2(lo as i64, hi as i64))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        Lane4::from_f32s(
            f32::from_bits(lo as u32),
            f32::from_bits((lo >> 32) as u32),
            f32::from_bits(hi as u32),
            f32::from_bits((hi >> 32) as u32),
        )
    }
}

#[inline(always)]
fn lane4_halves(v: Lane4) -> (u64, u64) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        (
            core::arch::wasm32::i64x2_extract_lane::<0>(v.0) as u64,
            core::arch::wasm32::i64x2_extract_lane::<1>(v.0) as u64,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let [b0, b1, b2, b3] = v.to_bits();
        (
            u64::from(b0) | (u64::from(b1) << 32),
            u64::from(b2) | (u64::from(b3) << 32),
        )
    }
}

#[inline(always)]
fn lane4_half(v: Lane4, high: bool) -> u64 {
    let [b0, b1, b2, b3] = v.to_bits();
    if high {
        u64::from(b2) | (u64::from(b3) << 32)
    } else {
        u64::from(b0) | (u64::from(b1) << 32)
    }
}

/// One candidate of the checked arg-dot3 scan, returning the requested half of the updated quad.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_best_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    cmp: CmpOp,
    best_lo: u64,
    best_hi: u64,
    high: bool,
) -> u64 {
    let (d0, d1, d2) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let dot = d0
        .mul(get_q4(regs, off, q))
        .add(d1.mul(get_q4(regs, off.wrapping_add(1), q)))
        .add(d2.mul(get_q4(regs, off.wrapping_add(2), q)));
    let best = lane4_from_halves(best_lo, best_hi);
    lane4_half(Lane4::select(cmp_mask4(cmp, dot, best), dot, best), high)
}

/// One candidate's component select for the checked arg-dot3 scan.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn arg_dot3_acc_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    cmp: CmpOp,
    comp: u8,
    best_lo: u64,
    best_hi: u64,
    acc_lo: u64,
    acc_hi: u64,
    high: bool,
) -> u64 {
    let (d0, d1, d2) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let (u, v, w) = (
        get_q4(regs, off, q),
        get_q4(regs, off.wrapping_add(1), q),
        get_q4(regs, off.wrapping_add(2), q),
    );
    let dot = d0.mul(u).add(d1.mul(v)).add(d2.mul(w));
    let best = lane4_from_halves(best_lo, best_hi);
    let mask = cmp_mask4(cmp, dot, best);
    let cand = match comp {
        0 => u,
        1 => v,
        _ => w,
    };
    let acc = lane4_from_halves(acc_lo, acc_hi);
    lane4_half(Lane4::select(mask, cand, acc), high)
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_arg_dot3_checked(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    score: u16,
    count: u8,
    cmp: CmpOp,
) {
    let seeded = score == SELF_SEED_SCORE;
    for_quads!(q, {
        let q = q as u8;
        if active.0[usize::from(q)].mask_any() {
            let (mut bl, mut bh);
            let (mut a0l, mut a0h);
            let (mut a1l, mut a1h);
            let (mut a2l, mut a2h);
            let mut off;
            if seeded {
                let (x0, x1, x2) = (
                    get_q4(regs, base, q),
                    get_q4(regs, base.wrapping_add(1), q),
                    get_q4(regs, base.wrapping_add(2), q),
                );
                let (d0, d1, d2) = (
                    get_q4(regs, dir, q),
                    get_q4(regs, dir.wrapping_add(1), q),
                    get_q4(regs, dir.wrapping_add(2), q),
                );
                (bl, bh) = lane4_halves(d0.mul(x0).add(d1.mul(x1)).add(d2.mul(x2)));
                (a0l, a0h) = lane4_halves(x0);
                (a1l, a1h) = lane4_halves(x1);
                (a2l, a2h) = lane4_halves(x2);
                off = base.wrapping_add(3);
            } else {
                (bl, bh) = lane4_halves(get_q4(regs, score, q));
                (a0l, a0h) = lane4_halves(get_q4(regs, dst, q));
                (a1l, a1h) = lane4_halves(get_q4(regs, dst.wrapping_add(1), q));
                (a2l, a2h) = lane4_halves(get_q4(regs, dst.wrapping_add(2), q));
                off = base;
            }
            for _ in if seeded { 1..count } else { 0..count } {
                let nbl = arg_dot3_best_step(regs, dir, off, q, cmp, bl, bh, false);
                let nbh = arg_dot3_best_step(regs, dir, off, q, cmp, bl, bh, true);
                let n0l = arg_dot3_acc_step(regs, dir, off, q, cmp, 0, bl, bh, a0l, a0h, false);
                let n0h = arg_dot3_acc_step(regs, dir, off, q, cmp, 0, bl, bh, a0l, a0h, true);
                let n1l = arg_dot3_acc_step(regs, dir, off, q, cmp, 1, bl, bh, a1l, a1h, false);
                let n1h = arg_dot3_acc_step(regs, dir, off, q, cmp, 1, bl, bh, a1l, a1h, true);
                let n2l = arg_dot3_acc_step(regs, dir, off, q, cmp, 2, bl, bh, a2l, a2h, false);
                let n2h = arg_dot3_acc_step(regs, dir, off, q, cmp, 2, bl, bh, a2l, a2h, true);
                bl = nbl;
                bh = nbh;
                a0l = n0l;
                a0h = n0h;
                a1l = n1l;
                a1h = n1h;
                a2l = n2l;
                a2h = n2h;
                off = off.wrapping_add(3);
            }
            set_q4(regs, dst, q, lane4_from_halves(a0l, a0h));
            set_q4(regs, dst.wrapping_add(1), q, lane4_from_halves(a1l, a1h));
            set_q4(regs, dst.wrapping_add(2), q, lane4_from_halves(a2l, a2h));
        }
    });
}

/// One candidate of the reduce-dot3 scan; the `C` ABI returns the updated accumulator in xmm1.
#[inline(never)]
#[allow(improper_ctypes_definitions)]
extern "C" fn reduce_dot3_cand(
    dir: &[Lane16; 3],
    cand: &[Lane16; 3],
    q_min: u32,
    acc_lo: u64,
    acc_hi: u64,
) -> Lane4 {
    let q = (q_min & 3) as usize;
    let is_min = q_min & 0x100 != 0;
    let (x, y, z) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let dot = x
        .mul(cand[0].0[q])
        .add(y.mul(cand[1].0[q]))
        .add(z.mul(cand[2].0[q]));
    let acc = lane4_from_halves(acc_lo, acc_hi);
    let mask = if is_min {
        Lane4::all_ones()
    } else {
        Lane4::zero()
    };
    Lane4::select(mask, acc.min(dot), acc.max(dot))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_quad(
    dir: &[Lane16; 3],
    cands: &[[Lane16; 3]],
    dst: &mut [Lane16; 1],
    active: &Lane16,
    is_min: bool,
    qi: usize,
) {
    let q = qi & 3;
    if !active.0[q].mask_any() {
        return;
    }
    let Some((first, rest)) = cands.split_first() else {
        return;
    };
    let (x, y, z) = (dir[0].0[q], dir[1].0[q], dir[2].0[q]);
    let acc = x
        .mul(first[0].0[q])
        .add(y.mul(first[1].0[q]))
        .add(z.mul(first[2].0[q]));
    let q_min = (q as u32) | (if is_min { 0x100 } else { 0 });
    let (acc_lo, acc_hi) = lane4_halves(acc);
    let (mut acc_lo, mut acc_hi) = (
        acc_lo.rotate_left(BEST_HALF_ROT),
        acc_hi.rotate_left(BEST_HALF_ROT),
    );
    for cand in rest {
        let next = reduce_dot3_cand(
            dir,
            cand,
            q_min,
            acc_lo.rotate_right(BEST_HALF_ROT),
            acc_hi.rotate_right(BEST_HALF_ROT),
        );
        let (lo, hi) = lane4_halves(next);
        acc_lo = lo.rotate_left(BEST_HALF_ROT);
        acc_hi = hi.rotate_left(BEST_HALF_ROT);
    }
    dst[0].0[q] = lane4_from_halves(
        acc_lo.rotate_right(BEST_HALF_ROT),
        acc_hi.rotate_right(BEST_HALF_ROT),
    );
}

/// Outlined `Op::ReduceDot3` body: per-quad min/max over `count` candidate dot products.
/// `is_min` is hoisted out of the quad loop.
#[inline(never)]
fn exec_reduce_dot3(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    count: u8,
    is_min: bool,
) {
    if count == 0 {
        return;
    }
    if let Some(w) = dot3_windows::<1>(regs, dst, dir, base, None, usize::from(count)) {
        let Dot3Windows {
            dir,
            cands,
            score: _,
            dst,
        } = w;
        for_quads!(q, {
            reduce_dot3_quad(dir, cands, dst, active, is_min, q);
        });
        return;
    }
    exec_reduce_dot3_checked(regs, active, dst, dir, base, count, is_min);
}

/// One candidate of the checked reduce-dot3 scan, returning the requested half of the accumulator.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn reduce_dot3_step(
    regs: &[Lane16],
    dir: u16,
    off: u16,
    q: u8,
    is_min: bool,
    acc_lo: u64,
    acc_hi: u64,
    high: bool,
) -> u64 {
    let (x, y, z) = (
        get_q4(regs, dir, q),
        get_q4(regs, dir.wrapping_add(1), q),
        get_q4(regs, dir.wrapping_add(2), q),
    );
    let dot = x
        .mul(get_q4(regs, off, q))
        .add(y.mul(get_q4(regs, off.wrapping_add(1), q)))
        .add(z.mul(get_q4(regs, off.wrapping_add(2), q)));
    let acc = lane4_from_halves(acc_lo, acc_hi);
    let next = if is_min { acc.min(dot) } else { acc.max(dot) };
    lane4_half(next, high)
}

#[cold]
#[inline(never)]
fn exec_reduce_dot3_checked(
    regs: &mut [Lane16],
    active: &Lane16,
    dst: u16,
    dir: u16,
    base: u16,
    count: u8,
    is_min: bool,
) {
    for_quads!(q, {
        let q = q as u8;
        if active.0[usize::from(q)].mask_any() {
            let (x, y, z) = (
                get_q4(regs, dir, q),
                get_q4(regs, dir.wrapping_add(1), q),
                get_q4(regs, dir.wrapping_add(2), q),
            );
            let acc = x
                .mul(get_q4(regs, base, q))
                .add(y.mul(get_q4(regs, base.wrapping_add(1), q)))
                .add(z.mul(get_q4(regs, base.wrapping_add(2), q)));
            let (mut al, mut ah) = lane4_halves(acc);
            let mut off = base.wrapping_add(3);
            for _ in 1..count {
                let nl = reduce_dot3_step(regs, dir, off, q, is_min, al, ah, false);
                let nh = reduce_dot3_step(regs, dir, off, q, is_min, al, ah, true);
                al = nl;
                ah = nh;
                off = off.wrapping_add(3);
            }
            set_q4(regs, dst, q, lane4_from_halves(al, ah));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{
        exec_sample, fast_op, run_slow, Ctx, FastRegs, FragmentBuiltins, LaneMasks, Outs, ShaderVm,
        SliceRegs, VertexBuiltins, FAST_REG_CAP,
    };
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{
        builtin_id, BitOp, BitUnOp, CmpOp, CompiledShader, NullSampler, Op, RawShader,
        ShaderReflection, ShaderStage, TextureSampler, VecBinOp, VecUnOp, MAX_MRT_OUTPUTS,
    };

    fn shader(ops: Vec<Op>, num_regs: usize, consts: Vec<(u16, f32)>) -> CompiledShader {
        // The VM trusts `builtin_mask`, so a hand-built shader must report its own loads.
        let mut reflection = ShaderReflection::default();
        for op in &ops {
            if let Op::LoadBuiltin { id, .. } = *op {
                reflection.builtin_mask |= 1u16 << id;
            }
        }
        CompiledShader {
            stage: ShaderStage::Fragment,
            setup_ops: Vec::new(),
            ops,
            num_regs,
            const_inits: consts,
            uniform_inits: Vec::new(),
            const_pool: Vec::new(),
            fast_ops: None,
            reflection,
            id: 0,
        }
    }

    fn lanes(f: impl Fn(usize) -> f32) -> Lane16 {
        Lane16::from_array(core::array::from_fn(f))
    }

    fn bits(lane: Lane16) -> [u32; 16] {
        let mut out = [0u32; 16];
        for q in 0..4usize {
            out[q * 4..q * 4 + 4].copy_from_slice(&lane.0[q].to_bits());
        }
        out
    }

    /// Runs one op through the fast and slow interpreters and returns both register files.
    fn run_both(
        op: Op,
        initial: &[Lane16; FAST_REG_CAP],
        active: Lane16,
    ) -> ([Lane16; FAST_REG_CAP], [Lane16; FAST_REG_CAP]) {
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
        let mut fast_regs = *initial;
        let mut slow_regs = *initial;
        let mut fast_masks = LaneMasks::new();
        let mut slow_masks = LaneMasks::new();
        let mut fast_outs = Outs {
            vert: None,
            frag: None,
        };
        let mut slow_outs = Outs {
            vert: None,
            frag: None,
        };
        let _ = fast_op::run(
            &compiled,
            &[op],
            FastRegs(&mut fast_regs),
            &mut fast_masks,
            &ctx,
            &mut fast_outs,
            active,
        );
        let _ = run_slow(
            SliceRegs(&mut slow_regs),
            &mut slow_masks,
            &ctx,
            &mut slow_outs,
            &[op],
            active,
        );
        (fast_regs, slow_regs)
    }

    fn builtins() -> FragmentBuiltins {
        FragmentBuiltins {
            frag_coord_x: lanes(|i| i as f32 + 0.5),
            frag_coord_y: lanes(|i| (i as f32) * 2.0),
            frag_coord_z: lanes(|_| 0.25),
            frag_coord_w: lanes(|_| 1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        }
    }

    #[test]
    fn batch_sample_preserves_inactive_lanes() {
        let active = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        let sampler = NullSampler;
        let ctx = Ctx {
            uniforms: &[],
            samplers: &sampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        for op in [
            Op::Sample2D {
                dst: 1,
                sampler: 0,
                u: 1,
                v: 2,
            },
            Op::Sample2DLod {
                dst: 1,
                sampler: 0,
                u: 1,
                v: 2,
                lod: 3,
            },
            Op::SampleCube {
                dst: 1,
                sampler: 0,
                x: 1,
                y: 2,
                z: 3,
            },
        ] {
            let initial: [Lane16; 8] =
                core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
            let mut expected = initial;
            for q in 0..4 {
                if !active.0[q].mask_any() {
                    continue;
                }
                let out = match op {
                    Op::Sample2D { .. } => sampler.sample_2d(0, initial[1].0[q], initial[2].0[q]),
                    Op::Sample2DLod { .. } => {
                        sampler.sample_2d_lod(0, initial[1].0[q], initial[2].0[q], initial[3].0[q])
                    }
                    Op::SampleCube { .. } => {
                        sampler.sample_cube(0, initial[1].0[q], initial[2].0[q], initial[3].0[q])
                    }
                    _ => unreachable!(),
                };
                for c in 0..4 {
                    expected[1 + c].0[q] = Lane4::select(active.0[q], out[c], expected[1 + c].0[q]);
                }
            }
            let mut actual = initial;
            exec_sample(&mut actual, &ctx, &active, op);
            for (actual, expected) in actual.into_iter().zip(expected) {
                assert_eq!(bits(actual), bits(expected), "{op:?}");
            }
        }
    }

    #[test]
    fn fast_slow_parity() {
        let mut ops = vec![
            Op::VecMov {
                count: 3,
                dst: 1,
                src: 0,
            },
            Op::VecMaskedMov {
                count: 3,
                dst: 1,
                src: 0,
            },
            Op::VecFmaddS {
                count: 3,
                dst: 1,
                a: 0,
                s: 1,
                c: 4,
            },
            Op::VecFmsubS {
                count: 3,
                dst: 1,
                a: 0,
                s: 1,
                c: 4,
            },
            Op::VecFmadd {
                count: 3,
                dst: 1,
                a: 0,
                b: 4,
                c: 8,
            },
            Op::VecSelect {
                count: 3,
                dst: 1,
                cond: 1,
                t: 0,
                f: 4,
            },
            Op::VecUn {
                op: VecUnOp::Neg,
                count: 3,
                dst: 1,
                src: 0,
            },
            Op::VecMaskedFmaddS {
                count: 3,
                dst: 1,
                a: 0,
                s: 1,
                c: 4,
            },
            Op::LoadInput { dst: 1, slot: 0 },
            Op::LoadInput { dst: 1, slot: 99 },
            Op::VecLoadInput {
                dst: 1,
                slot: 0,
                count: 3,
            },
            // A slot past one byte and a range past the fast file fall back to `Tag::Slow`.
            Op::VecLoadInput {
                dst: 1,
                slot: 300,
                count: 3,
            },
            Op::StoreOutput { src: 1, slot: 3 },
            Op::StoreOutput { src: 1, slot: 999 },
            Op::VecStoreOutput {
                src: 1,
                slot: 0,
                count: 3,
            },
            Op::VecStoreOutput {
                src: 1,
                slot: 300,
                count: 3,
            },
            Op::LoadBuiltin { dst: 1, id: 0 },
            Op::LoadBuiltin { dst: 1, id: 99 },
            Op::Sample2D {
                dst: 1,
                sampler: 0,
                u: 0,
                v: 4,
            },
            Op::Sample2DLod {
                dst: 1,
                sampler: 0,
                u: 0,
                v: 4,
                lod: 8,
            },
            Op::SampleCube {
                dst: 1,
                sampler: 0,
                x: 0,
                y: 4,
                z: 8,
            },
            Op::TexelFetch2D {
                dst: 1,
                sampler: 0,
                x: 0,
                y: 4,
                lod: 8,
            },
            Op::TextureSize2D {
                dst: 1,
                sampler: 0,
                lod: 8,
            },
            Op::DfDx { dst: 1, src: 0 },
            Op::DfDy { dst: 1, src: 0 },
            Op::Fwidth { dst: 1, src: 0 },
            Op::Sin { dst: 1, src: 0 },
            Op::Cos { dst: 1, src: 0 },
            Op::SinCos {
                dst_sin: 1,
                dst_cos: 2,
                src: 0,
            },
            Op::Exp2 { dst: 1, src: 0 },
            Op::Log2 { dst: 1, src: 0 },
            Op::Asin { dst: 1, src: 0 },
            Op::Acos { dst: 1, src: 0 },
            Op::Tanh { dst: 1, src: 0 },
            Op::Tan { dst: 1, src: 0 },
            Op::Atan { dst: 1, src: 0 },
            Op::Sinh { dst: 1, src: 0 },
            Op::Cosh { dst: 1, src: 0 },
            Op::Exp { dst: 1, src: 0 },
            Op::Log { dst: 1, src: 0 },
            Op::Mod { dst: 1, a: 0, b: 4 },
            Op::FloorMod { dst: 1, a: 0, b: 4 },
            Op::Cross3 { dst: 1, a: 0, b: 4 },
            Op::Sign { dst: 1, src: 0 },
            Op::Trunc { dst: 1, src: 0 },
            Op::Ceil { dst: 1, src: 0 },
            Op::Round { dst: 1, src: 0 },
            Op::BitBin {
                op: BitOp::And,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::BitBin {
                op: BitOp::Or,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::BitBin {
                op: BitOp::Xor,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::BitBin {
                op: BitOp::Shl,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::BitBin {
                op: BitOp::Shr,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::Pow { dst: 1, a: 0, b: 4 },
            Op::Atan2 { dst: 1, y: 0, x: 4 },
            Op::Step {
                dst: 1,
                edge: 4,
                x: 0,
            },
            Op::LoadConst { dst: 1, idx: 0 },
        ];
        for op in [
            VecUnOp::Floor,
            VecUnOp::Fract,
            VecUnOp::Abs,
            VecUnOp::Sqrt,
            VecUnOp::Exp,
            VecUnOp::Exp2,
            VecUnOp::Sin,
            VecUnOp::Cos,
        ] {
            ops.push(Op::VecUn {
                op,
                count: 3,
                dst: 1,
                src: 0,
            });
        }
        for op in [
            VecBinOp::Add,
            VecBinOp::Sub,
            VecBinOp::Mul,
            VecBinOp::Div,
            VecBinOp::Min,
            VecBinOp::Max,
            VecBinOp::Step,
            VecBinOp::StepR,
            VecBinOp::SubR,
            VecBinOp::DivR,
        ] {
            ops.push(Op::VecBin {
                op,
                count: 3,
                dst: 1,
                a: 0,
                b: 4,
            });
            ops.push(Op::VecBinS {
                op,
                count: 3,
                dst: 1,
                a: 0,
                s: 1,
            });
        }
        let inputs = [lanes(|i| i as f32 - 3.0)];
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        for fragment in [false, true] {
            for active in [Lane16::all_ones(), partial, Lane16::zero()] {
                for &op in &ops {
                    let original = core::array::from_fn::<_, FAST_REG_CAP, _>(|r| {
                        lanes(|i| (r as f32 + 1.0) * (i as f32 - 4.0))
                    });
                    let mut fast_regs = original;
                    let mut slow_regs = original;
                    let mut fast_vert = [Lane16::splat_f32(17.0); 4];
                    let mut slow_vert = fast_vert;
                    let mut fast_frag = [[Lane16::splat_f32(17.0); 4]; MAX_MRT_OUTPUTS];
                    let mut slow_frag = fast_frag;
                    let mut fast_out = Outs {
                        vert: Some(&mut fast_vert),
                        frag: Some(&mut fast_frag),
                    };
                    let mut slow_out = Outs {
                        vert: Some(&mut slow_vert),
                        frag: Some(&mut slow_frag),
                    };
                    let ctx = Ctx {
                        uniforms: &[],
                        samplers: &NullSampler,
                        builtins: &[Lane16::splat_f32(3.5), Lane16::splat_f32(-2.0)],
                        inputs: &inputs,
                        const_pool: &[],
                        fragment,
                        deriv_scale: 1.0,
                    };
                    let mut fast_masks = LaneMasks::new();
                    let mut slow_masks = LaneMasks::new();
                    let mut compiled = Vec::new();
                    assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
                    let fast_mask = fast_op::run(
                        &compiled,
                        &[op],
                        FastRegs(&mut fast_regs),
                        &mut fast_masks,
                        &ctx,
                        &mut fast_out,
                        active,
                    );
                    let slow_mask = run_slow(
                        SliceRegs(&mut slow_regs),
                        &mut slow_masks,
                        &ctx,
                        &mut slow_out,
                        &[op],
                        active,
                    );
                    assert_eq!(bits(fast_mask), bits(slow_mask), "{op:?}");
                    for (fast, slow) in fast_regs.into_iter().zip(slow_regs) {
                        assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                    }
                    for (fast, slow) in fast_vert.into_iter().zip(slow_vert) {
                        assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                    }
                    for (fast, slow) in fast_frag
                        .into_iter()
                        .flatten()
                        .zip(slow_frag.into_iter().flatten())
                    {
                        assert_eq!(bits(fast), bits(slow), "{op:?}, fragment={fragment}");
                    }
                }
            }
        }
    }

    /// Runs one binary op on r0/r4 through the packed and wide interpreters, returning r1.
    fn bit_op_both(op: Op, a: f32, b: f32) -> (Lane16, Lane16) {
        bit_op_lanes_both(op, [a; 16], [b; 16])
    }

    /// Runs one binary op with per-lane operands through both interpreters, returning r1.
    fn bit_op_lanes_both(op: Op, a: [f32; 16], b: [f32; 16]) -> (Lane16, Lane16) {
        let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
        fast_regs[0] = Lane16::from_array(a);
        fast_regs[4] = Lane16::from_array(b);
        let mut slow_regs = fast_regs;
        let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow_frag = fast_frag;
        let mut fast_out = Outs {
            vert: None,
            frag: Some(&mut fast_frag),
        };
        let mut slow_out = Outs {
            vert: None,
            frag: Some(&mut slow_frag),
        };
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut fast_masks = LaneMasks::new();
        let mut slow_masks = LaneMasks::new();
        let active = Lane16::all_ones();
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&[op], &mut compiled), "{op:?} encodes");
        fast_op::run(
            &compiled,
            &[op],
            FastRegs(&mut fast_regs),
            &mut fast_masks,
            &ctx,
            &mut fast_out,
            active,
        );
        run_slow(
            SliceRegs(&mut slow_regs),
            &mut slow_masks,
            &ctx,
            &mut slow_out,
            &[op],
            active,
        );
        (fast_regs[1], slow_regs[1])
    }

    /// Runs `ops` through the packed and wide interpreters, returning both register files.
    fn run_ops_both(
        ops: &[Op],
        inputs: &[Lane16],
        active: Lane16,
    ) -> ([Lane16; FAST_REG_CAP], [Lane16; FAST_REG_CAP]) {
        let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
        let mut slow_regs = fast_regs;
        let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow_frag = fast_frag;
        let mut fast_out = Outs {
            vert: None,
            frag: Some(&mut fast_frag),
        };
        let mut slow_out = Outs {
            vert: None,
            frag: Some(&mut slow_frag),
        };
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs,
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut fast_masks = LaneMasks::new();
        let mut slow_masks = LaneMasks::new();
        let mut compiled = Vec::new();
        assert!(fast_op::compile(ops, &mut compiled), "{ops:?} encodes");
        fast_op::run(
            &compiled,
            ops,
            FastRegs(&mut fast_regs),
            &mut fast_masks,
            &ctx,
            &mut fast_out,
            active,
        );
        run_slow(
            SliceRegs(&mut slow_regs),
            &mut slow_masks,
            &ctx,
            &mut slow_out,
            ops,
            active,
        );
        (fast_regs, slow_regs)
    }

    /// True when the quad holding `lane` is live; the dot3 ops are quad-granular.
    fn quad_live(active: Lane16, lane: usize) -> bool {
        active.0[lane / 4].mask_any()
    }

    /// Scalar `ReduceDot3`: min/max of `count` dot products with the VM's `a < b` tie rule.
    fn reduce_reference(
        inputs: &[Lane16],
        base: usize,
        count: u8,
        is_min: bool,
        active: Lane16,
    ) -> Lane16 {
        let mut out = [0.0f32; 16];
        for (lane, slot) in out.iter_mut().enumerate() {
            if !quad_live(active, lane) {
                continue;
            }
            let x = inputs[0].to_array()[lane];
            let y = inputs[1].to_array()[lane];
            let z = inputs[2].to_array()[lane];
            let at = |k: usize| {
                (
                    inputs[base + 3 * k].to_array()[lane],
                    inputs[base + 3 * k + 1].to_array()[lane],
                    inputs[base + 3 * k + 2].to_array()[lane],
                )
            };
            let (cx, cy, cz) = at(0);
            let mut acc = (x * cx + y * cy) + z * cz;
            for k in 1..usize::from(count) {
                let (cx, cy, cz) = at(k);
                let dot = (x * cx + y * cy) + z * cz;
                acc = if is_min {
                    if dot < acc {
                        dot
                    } else {
                        acc
                    }
                } else if acc < dot {
                    dot
                } else {
                    acc
                };
            }
            *slot = acc;
        }
        Lane16::from_array(out)
    }

    /// Scalar self-seeded `ArgDot3` (`cmp == Gt`) for one destination channel.
    fn arg_reference(
        inputs: &[Lane16],
        base: usize,
        count: u8,
        active: Lane16,
        channel: usize,
    ) -> Lane16 {
        let mut out = [0.0f32; 16];
        for (lane, slot) in out.iter_mut().enumerate() {
            if !quad_live(active, lane) {
                continue;
            }
            let d = [
                inputs[0].to_array()[lane],
                inputs[1].to_array()[lane],
                inputs[2].to_array()[lane],
            ];
            let at = |k: usize| {
                [
                    inputs[base + 3 * k].to_array()[lane],
                    inputs[base + 3 * k + 1].to_array()[lane],
                    inputs[base + 3 * k + 2].to_array()[lane],
                ]
            };
            let mut acc = at(0);
            let mut best = (d[0] * acc[0] + d[1] * acc[1]) + d[2] * acc[2];
            for k in 1..usize::from(count) {
                let c = at(k);
                let dot = (d[0] * c[0] + d[1] * c[1]) + d[2] * c[2];
                if dot > best {
                    best = dot;
                    acc = c;
                }
            }
            *slot = acc[channel];
        }
        Lane16::from_array(out)
    }

    #[test]
    fn integer_bitwise_ops_convert_lanes_to_i32() {
        // 6 & 3 = 2, 6 | 3 = 7, 6 ^ 3 = 5, and `~5` (5 ^ -1) = -6. The raw f32 bit patterns
        // would give 3, 6, 0 and a wrong `~`, so both interpreters must round-trip through `i32`.
        let cases = [
            (BitOp::And, 6.0, 3.0, 2.0),
            (BitOp::Or, 6.0, 3.0, 7.0),
            (BitOp::Xor, 6.0, 3.0, 5.0),
            (BitOp::Xor, 5.0, -1.0, -6.0),
            // Negative control: the shift ops already used `int_binop` and must not change.
            (BitOp::Shl, 1.0, 4.0, 16.0),
            (BitOp::Shr, 32.0, 2.0, 8.0),
            (BitOp::Shr, -16.0, 2.0, -4.0),
        ];
        for (bit, a, b, want) in cases {
            let op = Op::BitBin {
                op: bit,
                dst: 1,
                a: 0,
                b: 4,
            };
            let (fast, slow) = bit_op_both(op, a, b);
            assert_eq!(fast.to_array(), [want; 16], "{op:?} on FastRegs");
            assert_eq!(slow.to_array(), [want; 16], "{op:?} on SliceRegs");
        }
    }

    #[test]
    fn unsigned_right_shift_is_logical() {
        // 0xBC00_0000u >> 24u is 0x00BC, not the 0xFFFF_FFBC an arithmetic shift produces.
        let packed = 0xBC00_0000u32 as f32;
        let cases = [
            (BitOp::UShr, packed, 24.0, 0xBC as f32),
            (BitOp::UShr, packed, 16.0, 0xBC00u32 as f32),
            // The count masks to five bits: `33 & 31` shifts by one.
            (BitOp::UShr, 256.0, 33.0, 128.0),
            (BitOp::UShr, -16.0, 2.0, 0x3FFF_FFFCu32 as f32),
            // Negative controls: `Shr` stays arithmetic and sign-extends.
            (BitOp::Shr, packed, 24.0, -68.0),
            (BitOp::Shr, -16.0, 2.0, -4.0),
        ];
        for (bit, a, b, want) in cases {
            let op = Op::BitBin {
                op: bit,
                dst: 1,
                a: 0,
                b: 4,
            };
            let (fast, slow) = bit_op_both(op, a, b);
            assert_eq!(fast.to_array(), [want; 16], "{op:?} on FastRegs");
            assert_eq!(slow.to_array(), [want; 16], "{op:?} on SliceRegs");
        }
    }

    #[test]
    fn integer_bitwise_ops_keep_unsigned_high_bits() {
        // `packHalf2x16(vec2(0.0, -1.0))` is 0xBC00_0000 as a float. Casting through `i32`
        // saturates it to 0x7FFF_FFFF, so `& 0xFFFF` would return 0xFFFF instead of 0.
        let hi = 0x8000_0000u32 as f32;
        let packed = 0xBC00_0000u32 as f32;
        let cases = [
            (BitOp::And, packed, 65535.0, 0.0),
            (BitOp::And, hi, 65535.0, 0.0),
            (BitOp::And, hi, hi, i32::MIN as f32),
            (BitOp::Xor, packed, packed, 0.0),
            (BitOp::Xor, hi, -1.0, i32::MAX as f32),
            (BitOp::Shr, packed, 16.0, -17408.0),
            // Non-finite lanes convert to 0 instead of a saturated bit pattern.
            (BitOp::And, f32::NAN, 65535.0, 0.0),
            (BitOp::And, f32::INFINITY, 65535.0, 0.0),
        ];
        for (bit, a, b, want) in cases {
            let op = Op::BitBin {
                op: bit,
                dst: 1,
                a: 0,
                b: 4,
            };
            let (fast, slow) = bit_op_both(op, a, b);
            assert_eq!(fast.to_array(), [want; 16], "{op:?} on FastRegs");
            assert_eq!(slow.to_array(), [want; 16], "{op:?} on SliceRegs");
        }
    }

    /// Scalar `int_bits` model for the float-encoded integer lanes in `int_binop`.
    fn bit_ref(op: BitOp, a: f32, b: f32) -> f32 {
        let int_bits = |v: f32| if v.is_finite() { (v as i64) as i32 } else { 0 };
        let (p, q) = (int_bits(a), int_bits(b));
        let r = match op {
            BitOp::And => p & q,
            BitOp::Or => p | q,
            BitOp::Xor => p ^ q,
            BitOp::Shl => p << (q & 31),
            BitOp::Shr => p >> (q & 31),
            BitOp::UShr => ((p as u32) >> ((q as u32) & 31)) as i32,
        };
        r as f32
    }

    fn check_bit_lanes(bit: BitOp, a: [f32; 16], b: [f32; 16]) {
        let op = Op::BitBin {
            op: bit,
            dst: 1,
            a: 0,
            b: 4,
        };
        let (fast, slow) = bit_op_lanes_both(op, a, b);
        let want: [f32; 16] = core::array::from_fn(|i| bit_ref(bit, a[i], b[i]));
        let want = want.map(f32::to_bits);
        assert_eq!(bits(fast), want, "{bit:?} on FastRegs");
        assert_eq!(bits(slow), want, "{bit:?} on SliceRegs");
    }

    #[test]
    fn bitwise_simd_matches_scalar_across_lanes_and_shifts() {
        let a = [
            6.0,
            -1.0,
            0.0,
            -16.0,
            0xBC00_0000u32 as f32,
            2147483648.0,
            -2147483648.0,
            3154116608.0,
            -0.5,
            0.5,
            1e9,
            -1e9,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            4294967296.0,
        ];
        let b_mixed = [
            3.0, 2.0, 1.0, 2.0, 24.0, 16.0, 0.0, 24.0, 1.0, 3.0, 7.0, 11.0, 1.0, 1.0, 1.0, 1.0,
        ];
        for bit in [BitOp::And, BitOp::Or, BitOp::Xor] {
            check_bit_lanes(bit, a, b_mixed);
        }
        // BitNot lowers to `x ^ -1`; check it against the same scalar model.
        check_bit_lanes(BitOp::Xor, a, [-1.0; 16]);
        // Uniform shifts cover 0/1/31/32, and `per_quad` gives each quad one uniform count.
        for bit in [BitOp::Shl, BitOp::Shr, BitOp::UShr] {
            for amount in [0.0, 1.0, 31.0, 32.0, -1.0, 33.0] {
                check_bit_lanes(bit, a, [amount; 16]);
            }
            check_bit_lanes(bit, a, b_mixed);
            let per_quad = [
                0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 31.0, 31.0, 31.0, 31.0, 32.0, 32.0, 32.0,
                32.0,
            ];
            check_bit_lanes(bit, a, per_quad);
            // Varying counts within one quad take the per-lane scalar shift path.
            let varying = [
                0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 31.0, 32.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0,
                14.0,
            ];
            check_bit_lanes(bit, a, varying);
        }
        // Exceptional shift counts in the right operand also fall back to the scalar model.
        let safe_a = [6.0; 16];
        let bad_b = [
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            1.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            4294967296.0,
        ];
        check_bit_lanes(BitOp::Xor, safe_a, bad_b);
        check_bit_lanes(BitOp::Shl, safe_a, bad_b);
    }

    #[test]
    fn bitwise_conversion_matches_scalar_across_exponents() {
        let mut state = 0x1234_5678u32;
        for _ in 0..64 {
            let mut vals = [0.0f32; 16];
            for v in &mut vals {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v = f32::from_bits(state);
            }
            check_bit_lanes(BitOp::Xor, vals, [0.0; 16]);
            check_bit_lanes(BitOp::And, vals, [0x7FFF_FFFFu32 as f32; 16]);
        }
    }

    #[test]
    fn boolean_mask_ops_keep_their_raw_bits() {
        // Negative control: `Op::And`/`Op::Or` are lane masks over f32 bits, not integer ops.
        let (fast, slow) = bit_op_both(Op::And { dst: 1, a: 0, b: 4 }, 6.0, 3.0);
        assert_eq!(fast.to_array(), [3.0; 16], "0x40C00000 & 0x40400000");
        assert_eq!(slow.to_array(), [3.0; 16]);
        let (fast, slow) = bit_op_both(Op::Or { dst: 1, a: 0, b: 4 }, 6.0, 3.0);
        assert_eq!(fast.to_array(), [6.0; 16], "0x40C00000 | 0x40400000");
        assert_eq!(slow.to_array(), [6.0; 16]);
    }

    #[test]
    fn fast_cache_is_keyed_on_shader_id_not_the_ops_pointer() {
        let mut vm = ShaderVm::new();
        let unkeyed = shader(vec![Op::Mov { dst: 1, src: 0 }], 2, Vec::new());
        // A hand-built shader has id 0 and is never cached, so it always rebuilds.
        vm.sync_fast(&unkeyed);
        assert_eq!(vm.fast_key, None);
        vm.sync_fast(&unkeyed);
        assert_eq!(vm.fast_key, None);
        let mut keyed = unkeyed.clone();
        keyed.id = 7;
        vm.sync_fast(&keyed);
        assert_eq!(vm.fast_key, Some(7));
        // A different shader at the same allocation carries a different id and misses the cache.
        let mut other = keyed.clone();
        other.id = 8;
        vm.sync_fast(&other);
        assert_eq!(vm.fast_key, Some(8));
    }

    #[test]
    fn hot_ops_encode_to_dedicated_tags_not_slow() {
        // `Log`/`Exp`/`Cross3`/`BitBin`, the rare-math set and the indexed loads each reach a
        // dedicated handler; only an indexed load whose fields do not fit stays generic.
        use super::fast_op::{compile, Tag};
        for op in [
            Op::Log { dst: 1, src: 0 },
            Op::Exp { dst: 1, src: 0 },
            Op::Tan { dst: 1, src: 0 },
            Op::Atan { dst: 1, src: 0 },
            Op::Sinh { dst: 1, src: 0 },
            Op::Cosh { dst: 1, src: 0 },
            Op::Cross3 { dst: 1, a: 0, b: 4 },
            Op::Mod { dst: 1, a: 0, b: 4 },
            Op::FloorMod { dst: 1, a: 0, b: 4 },
            Op::Sign { dst: 1, src: 0 },
            Op::Trunc { dst: 1, src: 0 },
            Op::Ceil { dst: 1, src: 0 },
            Op::Round { dst: 1, src: 0 },
            Op::BitBin {
                op: BitOp::And,
                dst: 1,
                a: 0,
                b: 4,
            },
            Op::LoadBuiltin { dst: 1, id: 0 },
            Op::VecLoadInput {
                dst: 1,
                slot: 0,
                count: 3,
            },
            Op::VecStoreOutput {
                src: 1,
                slot: 0,
                count: 3,
            },
        ] {
            let mut out = Vec::new();
            assert!(compile(&[op], &mut out), "{op:?} encodes");
            assert_ne!(
                out[0].tag(),
                Tag::Slow,
                "{op:?} must not take the cold detour"
            );
        }
        let mut out = Vec::new();
        let indexed = Op::LoadUniformIndexed {
            dst: 1,
            base: 0,
            idx: 2,
            stride: 1,
            len: 4,
        };
        assert!(compile(&[indexed], &mut out));
        assert_eq!(out[0].tag(), Tag::LoadUniformIndexed);
        let reg_indexed = Op::LoadRegIndexed {
            dst: 1,
            base: 0,
            idx: 2,
            stride: 1,
            len: 4,
        };
        assert!(compile(&[reg_indexed], &mut out));
        assert_eq!(out[0].tag(), Tag::LoadRegIndexed);
        // A length past one byte still falls back to the shared cold handler.
        let wide = Op::LoadUniformIndexed {
            dst: 1,
            base: 0,
            idx: 2,
            stride: 1,
            len: 300,
        };
        assert!(compile(&[wide], &mut out));
        assert_eq!(out[0].tag(), Tag::Slow);
    }

    #[test]
    fn load_const_rematerializes_bit_exact_splats() {
        // A shader past the fast-path cap re-splats constants with `Op::LoadConst`; the result
        // must reproduce the pinned register's bits, NaN payload included, on both interpreters.
        let pool = [
            1.0f32.to_bits(),
            (-0.0f32).to_bits(),
            0x7FC0_1234,
            2.5f32.to_bits(),
        ];
        let ops = vec![
            Op::LoadConst { dst: 0, idx: 0 },
            Op::LoadConst { dst: 1, idx: 1 },
            Op::LoadConst { dst: 2, idx: 2 },
            Op::LoadConst { dst: 3, idx: 3 },
            // An index past the pool splats zero rather than panicking.
            Op::LoadConst { dst: 4, idx: 99 },
        ];
        let mut ops = ops;
        for slot in 0..5u16 {
            ops.push(Op::StoreOutput { slot, src: slot });
        }
        let mut fast = shader(ops, 8, Vec::new());
        fast.const_pool = pool.to_vec();
        // The same program past the register cap runs the wide interpreter.
        let mut slow = fast.clone();
        slow.num_regs = 300;
        let mut fast_out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow_out = fast_out;
        for (shader, out) in [(&fast, &mut fast_out), (&slow, &mut slow_out)] {
            let mut vm = ShaderVm::new();
            vm.init_draw(shader, &[], &NullSampler);
            vm.exec_fragment(
                shader,
                &[],
                &NullSampler,
                &builtins(),
                &[],
                Lane16::all_ones(),
                out,
            );
        }
        let want: Vec<u32> = pool.iter().copied().chain([0]).collect();
        for (slot, want) in want.iter().enumerate() {
            for out in [&fast_out, &slow_out] {
                for (lane, got) in out_slot(out, slot).to_array().iter().enumerate() {
                    assert_eq!(got.to_bits(), *want, "slot {slot} lane {lane}");
                }
            }
        }
    }

    #[test]
    fn step_matches_ge_and_one_for_nan_edges() {
        // `Step`/`VecBinOp::Step`/`StepR` must agree bit for bit with the `Ge` + `And(1.0)`
        // lowering they replace, including a NaN edge, and must never swap edge and x.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 6, slot: 2 },
            Op::LoadInput { dst: 7, slot: 3 },
            // Scalar `step(edge = 6, x = 0)`.
            Op::Step {
                dst: 10,
                edge: 6,
                x: 0,
            },
            Op::Ge {
                dst: 20,
                a: 0,
                b: 6,
            },
            Op::And {
                dst: 30,
                a: 20,
                b: 5,
            },
            // `step(vec2 edge, vec2 x)`.
            Op::VecBin {
                op: VecBinOp::Step,
                count: 2,
                dst: 11,
                a: 6,
                b: 0,
            },
            Op::Ge {
                dst: 21,
                a: 0,
                b: 6,
            },
            Op::And {
                dst: 31,
                a: 21,
                b: 5,
            },
            Op::Ge {
                dst: 22,
                a: 1,
                b: 7,
            },
            Op::And {
                dst: 32,
                a: 22,
                b: 5,
            },
            // `step(float edge, vec2 x)`.
            Op::VecBinS {
                op: VecBinOp::StepR,
                count: 2,
                dst: 13,
                a: 0,
                s: 6,
            },
            Op::Ge {
                dst: 23,
                a: 0,
                b: 6,
            },
            Op::And {
                dst: 33,
                a: 23,
                b: 5,
            },
            Op::Ge {
                dst: 24,
                a: 1,
                b: 6,
            },
            Op::And {
                dst: 34,
                a: 24,
                b: 5,
            },
            // `step(vec2 edge, float x)`.
            Op::VecBinS {
                op: VecBinOp::Step,
                count: 2,
                dst: 15,
                a: 6,
                s: 0,
            },
            Op::Ge {
                dst: 25,
                a: 0,
                b: 6,
            },
            Op::And {
                dst: 35,
                a: 25,
                b: 5,
            },
            Op::Ge {
                dst: 26,
                a: 0,
                b: 7,
            },
            Op::And {
                dst: 36,
                a: 26,
                b: 5,
            },
        ];
        let mut ops = ops;
        for (slot, src) in (0u16..).zip([10u16, 11, 12, 13, 14, 15, 16]) {
            ops.push(Op::StoreOutput { slot, src });
        }
        for (slot, src) in (7u16..).zip([30u16, 31, 32, 33, 34, 35, 36]) {
            ops.push(Op::StoreOutput { slot, src });
        }
        let shader = shader(ops, 40, vec![(5, 1.0)]);
        let inputs = vec![
            lanes(|i| [f32::NAN, -2.0, -1.0, -0.0, 0.0, 1.0, 2.0, f32::INFINITY][i % 8]),
            lanes(|i| [f32::NAN, 3.0, -3.0, 0.5, 0.0, -0.0, 1.0, -1.0][i % 8]),
            lanes(|_| f32::NAN),
            lanes(|i| (i as f32) * 0.25 - 2.0),
        ];
        let mut out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut out,
        );
        // Slots 0..7 hold the fused forms, slots 7..14 the `Ge` + `And(1.0)` reference.
        for k in 0..7usize {
            assert_eq!(
                bits(out_slot(&out, k)),
                bits(out_slot(&out, 7 + k)),
                "channel {k}"
            );
        }
    }

    #[test]
    fn fast_vector_encoding_rejects_register_wraparound() {
        let mut compiled = Vec::new();
        assert!(fast_op::compile(
            &[Op::VecMov {
                count: 2,
                dst: 254,
                src: 0
            }],
            &mut compiled
        ));
        assert!(fast_op::compile(
            &[Op::VecMov {
                count: 1,
                dst: 255,
                src: 0
            }],
            &mut compiled
        ));
        for op in [
            Op::VecMov {
                count: 2,
                dst: 255,
                src: 0,
            },
            Op::VecMov {
                count: 2,
                dst: 0,
                src: 255,
            },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 2,
                dst: 0,
                a: 255,
                b: 0,
            },
            Op::VecBin {
                op: VecBinOp::Add,
                count: 2,
                dst: 0,
                a: 0,
                b: 255,
            },
            Op::VecBinS {
                op: VecBinOp::Add,
                count: 2,
                dst: 0,
                a: 0,
                s: 256,
            },
            Op::VecFmaddS {
                count: 2,
                dst: 0,
                a: 0,
                s: 0,
                c: 255,
            },
            Op::VecFmadd {
                count: 2,
                dst: 0,
                a: 0,
                b: 0,
                c: 255,
            },
            Op::VecSelect {
                count: 2,
                dst: 0,
                cond: 256,
                t: 0,
                f: 0,
            },
            Op::VecSelect {
                count: 2,
                dst: 0,
                cond: 0,
                t: 255,
                f: 0,
            },
            Op::VecSelect {
                count: 2,
                dst: 0,
                cond: 0,
                t: 0,
                f: 255,
            },
        ] {
            assert!(!fast_op::compile(&[op], &mut compiled), "{op:?}");
        }
    }

    #[test]
    fn vertex_return_vec4_fills_up_to_four_output_slots_and_stops() {
        let shader = shader(
            vec![
                Op::ReturnVec4 { src: 4 },
                Op::StoreOutput { slot: 0, src: 0 },
            ],
            8,
            vec![(0, 9.0), (4, 0.25), (5, 0.5), (6, 0.75), (7, 1.0)],
        );
        let builtins = VertexBuiltins {
            vertex_id: Lane16::zero(),
            instance_id: Lane16::zero(),
        };
        // Three slots saturate the write; the trailing store must never run.
        let mut outputs = vec![Lane16::zero(); 3];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_vertex(&shader, &[], &NullSampler, &builtins, &[], &mut outputs);
        assert_eq!(outputs[0].to_array(), [0.25; 16]);
        assert_eq!(outputs[1].to_array(), [0.5; 16]);
        assert_eq!(outputs[2].to_array(), [0.75; 16]);
    }

    #[test]
    fn vec_mov_keeps_the_sequential_write_order_for_overlapping_ranges() {
        // `dst = src + 1` propagates each fresh value into the next lane, as the loop did.
        let shader = shader(
            vec![
                Op::VecMov {
                    count: 3,
                    dst: 1,
                    src: 0,
                },
                Op::StoreOutput { slot: 0, src: 1 },
                Op::StoreOutput { slot: 1, src: 2 },
                Op::StoreOutput { slot: 2, src: 3 },
            ],
            8,
            vec![(0, 2.0), (1, 5.0), (2, 6.0), (3, 7.0)],
        );
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        for (slot, value) in outputs[0].iter().take(3).enumerate() {
            assert_eq!(value.to_array(), [2.0; 16], "slot {slot}");
        }
    }

    #[test]
    fn vertex_stage_transforms_sixteen_vertices() {
        let shader = shader(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Mul { dst: 1, a: 0, b: 2 },
                Op::StoreOutput { slot: 0, src: 1 },
                Op::LoadInput { dst: 3, slot: 1 },
                Op::StoreOutput { slot: 1, src: 3 },
            ],
            4,
            vec![(2, 2.0)],
        );
        let inputs = vec![lanes(|i| i as f32), lanes(|i| 100.0 + i as f32)];
        let mut outputs = vec![Lane16::zero(); 5];
        let builtins = VertexBuiltins {
            vertex_id: lanes(|i| i as f32),
            instance_id: lanes(|_| 7.0),
        };
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_vertex(&shader, &[], &NullSampler, &builtins, &inputs, &mut outputs);
        assert_eq!(outputs[0].to_array(), lanes(|i| i as f32 * 2.0).to_array());
        assert_eq!(outputs[1].to_array(), inputs[1].to_array());
        assert_eq!(outputs[2].to_array(), [0.0; 16]);
    }

    #[test]
    fn derivatives_match_the_lane_helpers() {
        let shader = shader(
            vec![
                Op::LoadBuiltin {
                    dst: 0,
                    id: builtin_id::FRAG_COORD_X,
                },
                Op::DfDx { dst: 1, src: 0 },
                Op::DfDy { dst: 2, src: 0 },
                Op::Fwidth { dst: 3, src: 0 },
                Op::StoreOutput { slot: 0, src: 1 },
                Op::StoreOutput { slot: 1, src: 2 },
                Op::StoreOutput { slot: 2, src: 3 },
            ],
            4,
            Vec::new(),
        );
        let b = builtins();
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &b,
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(bits(outputs[0][0]), bits(b.frag_coord_x.dfdx()));
        assert_eq!(bits(outputs[0][1]), bits(b.frag_coord_x.dfdy()));
        assert_eq!(bits(outputs[0][2]), bits(b.frag_coord_x.fwidth()));
        assert_eq!(outputs[0][3].to_array(), [0.0; 16]);
    }

    /// The coarse `4x4` super-quad packs lane centres two pixels apart, so the half scale
    /// turns `dFdx(gl_FragCoord.x)` back into the one-pixel derivative instead of `2.0`.
    #[test]
    fn deriv_scale_halves_coarse_super_quad_derivatives() {
        let shader = shader(
            vec![
                Op::LoadBuiltin {
                    dst: 0,
                    id: builtin_id::FRAG_COORD_X,
                },
                Op::LoadBuiltin {
                    dst: 4,
                    id: builtin_id::FRAG_COORD_Y,
                },
                Op::DfDx { dst: 1, src: 0 },
                Op::DfDy { dst: 2, src: 4 },
                Op::LoadInput { dst: 6, slot: 0 },
                Op::Fwidth { dst: 3, src: 6 },
                Op::StoreOutput { slot: 0, src: 1 },
                Op::StoreOutput { slot: 1, src: 2 },
                Op::StoreOutput { slot: 2, src: 3 },
            ],
            8,
            Vec::new(),
        );
        // Lane centres of one 4x4 super-quad: `x` and `y` step two pixels between lanes.
        let mut b = builtins();
        b.frag_coord_x = lanes(|i| 0.5 + ((i & 1) as f32) * 2.0);
        b.frag_coord_y = lanes(|i| 64.0 - 0.5 - (((i >> 1) & 1) as f32) * 2.0);
        // A varying that steps two in both directions, so `fwidth` spans four unscaled.
        let inputs = vec![lanes(|i| {
            ((i & 1) as f32) * 2.0 + (((i >> 1) & 1) as f32) * 2.0
        })];
        let render = |scale: f32| {
            let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm = ShaderVm::new();
            vm.set_deriv_scale(scale);
            vm.init_draw(&shader, &[], &NullSampler);
            vm.exec_fragment(
                &shader,
                &[],
                &NullSampler,
                &b,
                &inputs,
                Lane16::all_ones(),
                &mut outputs,
            );
            outputs
        };
        // Negative control: the tight packing keeps the raw two-pixel difference.
        let raw = render(1.0);
        assert_eq!(raw[0][0].to_array(), [2.0; 16], "unscaled dFdx");
        assert_eq!(raw[0][1].to_array(), [2.0; 16], "unscaled dFdy");
        assert_eq!(raw[0][2].to_array(), [4.0; 16], "unscaled fwidth");
        let scaled = render(0.5);
        assert_eq!(
            scaled[0][0].to_array(),
            [1.0; 16],
            "dFdx(gl_FragCoord.x) is one pixel"
        );
        assert_eq!(
            scaled[0][1].to_array(),
            [1.0; 16],
            "dFdy(gl_FragCoord.y) is one pixel"
        );
        assert_eq!(
            scaled[0][2].to_array(),
            [2.0; 16],
            "fwidth spans one pixel each way"
        );
    }

    #[test]
    fn discard_retires_partial_lanes_and_returns_the_survivors() {
        // if (fx < 8.5) discard; out = color;
        let shader = shader(
            vec![
                Op::LoadBuiltin {
                    dst: 0,
                    id: builtin_id::FRAG_COORD_X,
                },
                Op::Lt {
                    dst: 10,
                    a: 0,
                    b: 11,
                },
                Op::MaskPush { cond: 10, skip: 3 },
                Op::Discard,
                Op::MaskPop,
                Op::StoreOutput { slot: 0, src: 20 },
                Op::StoreOutput { slot: 1, src: 21 },
                Op::StoreOutput { slot: 2, src: 22 },
                Op::StoreOutput { slot: 3, src: 23 },
            ],
            24,
            vec![(11, 8.5), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
        );
        let active = Lane16([
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::mask_from_bools([false, false, true, true]),
            Lane4::all_ones(),
            Lane4::mask_from_bools([true, true, false, false]),
        ]);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            active,
            &mut outputs,
        );
        let alive_bits = bits(alive);
        let active_bits = bits(active);
        let fx = builtins().frag_coord_x.to_array();
        for lane in 0..16 {
            let discarded = active_bits[lane] != 0 && fx[lane] < 8.5;
            assert_eq!(alive_bits[lane] != 0, !discarded, "lane {lane}");
        }
        // Every surviving lane sees the constant color.
        assert_eq!(outputs[0][0].to_array()[9], 0.25);
        assert_eq!(outputs[0][3].to_array()[9], 1.0);
    }

    #[test]
    fn return_vec4_writes_the_primary_output_and_stops() {
        let shader = shader(
            vec![
                Op::ReturnVec4 { src: 20 },
                Op::StoreOutput { slot: 0, src: 0 },
            ],
            24,
            vec![(0, 9.0), (20, 0.25), (21, 0.5), (22, 0.75), (23, 1.0)],
        );
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(bits(alive), [u32::MAX; 16]);
        assert_eq!(outputs[0][0].to_array(), [0.25; 16]);
        assert_eq!(outputs[0][3].to_array(), [1.0; 16]);
        // The op after the return never ran.
        assert_eq!(outputs[0][0].to_array()[0], 0.25);
    }

    fn vec_ops() -> Vec<Op> {
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
            Op::LoadInput { dst: 3, slot: 3 },
            Op::LoadInput { dst: 4, slot: 4 },
            Op::LoadInput { dst: 5, slot: 5 },
            Op::LoadInput { dst: 7, slot: 6 },
            Op::Lt {
                dst: 8,
                a: 7,
                b: 20,
            },
            Op::VecSelect {
                count: 3,
                dst: 10,
                cond: 8,
                t: 0,
                f: 1,
            },
            Op::VecFmadd {
                count: 3,
                dst: 13,
                a: 0,
                b: 1,
                c: 2,
            },
            Op::VecFmsubS {
                count: 3,
                dst: 16,
                a: 0,
                s: 6,
                c: 2,
            },
        ];
        for (slot, src) in [
            (0u16, 10u16),
            (1, 11),
            (2, 12),
            (4, 13),
            (5, 14),
            (6, 15),
            (8, 16),
            (9, 17),
            (10, 18),
        ] {
            ops.push(Op::StoreOutput { slot, src });
        }
        ops
    }

    fn vec_inputs() -> Vec<Lane16> {
        vec![
            lanes(|i| i as f32),
            lanes(|i| 100.0 + i as f32),
            lanes(|i| 0.5 * i as f32 - 3.0),
            lanes(|i| (i as f32).sqrt()),
            lanes(|i| 2.0 - 0.125 * i as f32),
            lanes(|i| (i * i) as f32 * 0.01),
            lanes(|i| i as f32),
        ]
    }

    #[test]
    fn vec_select_fmadd_fmsub_are_lane_exact() {
        let shader = shader(vec_ops(), 32, vec![(6, 0.25), (20, 8.0)]);
        let inputs = vec_inputs();
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(bits(alive), [u32::MAX; 16]);
        let cond = inputs[6].lt(Lane16::splat_f32(8.0));
        let s = Lane16::splat_f32(0.25);
        for l in 0..3usize {
            let selected = Lane16::select(cond, inputs[l], inputs[l + 1]);
            assert_eq!(bits(outputs[0][l]), bits(selected), "select {l}");
            let fused = inputs[l].mul_add(inputs[l + 1], inputs[l + 2]);
            assert_eq!(bits(outputs[1][l]), bits(fused), "fmadd {l}");
            let scaled = inputs[l].mul_sub(s, inputs[l + 2]);
            assert_eq!(bits(outputs[2][l]), bits(scaled), "fmsubS {l}");
        }
    }

    #[test]
    fn fast_and_slice_register_paths_agree() {
        let inputs = vec_inputs();
        let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let fast_shader = shader(vec_ops(), 32, vec![(6, 0.25), (20, 8.0)]);
        let slow_shader = shader(vec_ops(), 300, vec![(6, 0.25), (20, 8.0)]);
        let mut vm = ShaderVm::new();
        vm.init_draw(&fast_shader, &[], &NullSampler);
        let fast_alive = vm.exec_fragment(
            &fast_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut fast,
        );
        let mut vm = ShaderVm::new();
        vm.init_draw(&slow_shader, &[], &NullSampler);
        let slow_alive = vm.exec_fragment(
            &slow_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut slow,
        );
        assert_eq!(bits(fast_alive), bits(slow_alive));
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(
                    bits(fast[slot][lane]),
                    bits(slow[slot][lane]),
                    "slot {slot} lane {lane}"
                );
            }
        }
        // Both paths really executed the vector ops.
        assert_ne!(bits(fast[0][0]), [0u32; 16]);
    }

    #[test]
    fn divergent_return_vec4_stops_after_both_branches() {
        // if (x < 8) return a; else return b; the trailing stores must never run.
        let shader = shader(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::IfCmp {
                    op: CmpOp::Lt,
                    a: 0,
                    b: 1,
                    skip: 3,
                },
                Op::ReturnVec4 { src: 10 },
                Op::MaskElse { skip: 5 },
                Op::ReturnVec4 { src: 20 },
                Op::MaskPop,
                Op::StoreOutput { slot: 4, src: 30 },
                Op::StoreOutput { slot: 5, src: 31 },
            ],
            32,
            vec![
                (1, 8.0),
                (10, 0.25),
                (11, 0.5),
                (12, 0.75),
                (13, 1.0),
                (20, 2.0),
                (21, 3.0),
                (22, 4.0),
                (23, 5.0),
                (30, 6.0),
                (31, 7.0),
            ],
        );
        let inputs = vec![lanes(|i| i as f32)];
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        assert_eq!(bits(alive), [u32::MAX; 16]);
        let cond = inputs[0].lt(Lane16::splat_f32(8.0));
        for (c, slot) in outputs[0].iter().enumerate() {
            let taken = Lane16::splat_f32(0.25 * (c as f32 + 1.0));
            let other = Lane16::splat_f32(2.0 + c as f32);
            assert_eq!(
                bits(*slot),
                bits(Lane16::select(cond, taken, other)),
                "channel {c}"
            );
        }
        // Both halves returned, so the interpreter stopped before the trailing stores.
        assert_eq!(bits(outputs[1][0]), [0u32; 16]);
        assert_eq!(bits(outputs[1][1]), [0u32; 16]);
    }

    #[test]
    fn inactive_quads_skip_transcendental_work() {
        // Sin/Cos/SinCos/Exp/Pow write only the quads that are active in this batch.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Sin { dst: 1, src: 0 },
            Op::Cos { dst: 2, src: 0 },
            Op::SinCos {
                dst_sin: 3,
                dst_cos: 4,
                src: 0,
            },
            Op::Exp { dst: 5, src: 0 },
            Op::Pow { dst: 6, a: 0, b: 7 },
        ];
        ops.extend((0..6u16).map(|c| Op::StoreOutput {
            slot: c,
            src: 1 + c,
        }));
        let work_shader = shader(ops, 8, vec![(7, 2.0)]);
        let stores = shader(
            (0..6u16)
                .map(|c| Op::StoreOutput {
                    slot: c,
                    src: 1 + c,
                })
                .collect(),
            8,
            Vec::new(),
        );
        let inputs = vec![lanes(|i| 0.25 * i as f32 - 2.0)];
        let only_even = Lane16([
            Lane4::all_ones(),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::zero(),
        ]);
        let only_odd = Lane16::all_ones().andnot(only_even);
        let mut vm = ShaderVm::new();
        vm.init_draw(&work_shader, &[], &NullSampler);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        vm.exec_fragment(
            &work_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            only_even,
            &mut outputs,
        );
        // A second batch reads the registers the first one left, for the quads it never touched.
        vm.exec_fragment(
            &stores,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            only_odd,
            &mut outputs,
        );
        let skipped = [0u32; 16];
        for slot in 0..6usize {
            let got = out_slot(&outputs, slot).to_array();
            for lane in [4usize, 5, 6, 7, 12, 13, 14, 15] {
                assert_eq!(
                    got[lane].to_bits(),
                    skipped[lane],
                    "slot {slot} lane {lane}"
                );
            }
        }
        // The active quads really did compute, and their values survive the second batch.
        let mut vm = ShaderVm::new();
        vm.init_draw(&work_shader, &[], &NullSampler);
        let mut full = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        vm.exec_fragment(
            &work_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut full,
        );
        let x = inputs[0].to_array();
        let sin = out_slot(&full, 0).to_array();
        let exp = out_slot(&full, 4).to_array();
        for (lane, xv) in x.iter().enumerate() {
            assert_eq!(sin[lane], xv.sin(), "sin lane {lane}");
            assert_eq!(exp[lane], xv.exp(), "exp lane {lane}");
        }
    }

    #[test]
    fn unary_transcendentals_match_edges_and_partial_masks() {
        let edge_input = Lane16::from_array([
            -0.0,
            0.0,
            -1.0,
            1.0,
            -0.5,
            0.5,
            2.5,
            -2.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            100.0,
            65_536.0,
            65_537.0,
            -65_537.0,
            1.0e6,
        ]);
        let in_range = lanes(|i| (i as f32 - 8.0) * 0.75);
        let one_out = lanes(|i| if i == 15 { 70_000.0 } else { 0.25 * i as f32 });
        let partial = Lane16([
            Lane4::all_ones(),
            Lane4::zero(),
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::zero(),
        ]);
        let ops = [
            Op::Sin { dst: 1, src: 0 },
            Op::Cos { dst: 1, src: 0 },
            Op::Exp { dst: 1, src: 0 },
            Op::Exp2 { dst: 1, src: 0 },
            Op::Log { dst: 1, src: 0 },
            Op::Log2 { dst: 1, src: 0 },
        ];
        for (label, input) in [
            ("edges", edge_input),
            ("range", in_range),
            ("one_out", one_out),
        ] {
            let initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
                if r == 0 {
                    input
                } else {
                    lanes(|i| (r * 16 + i) as f32 + 0.5)
                }
            });
            for op in ops {
                let (full_fast, full_slow) = run_both(op, &initial, Lane16::all_ones());
                assert_eq!(
                    bits(full_fast[1]),
                    bits(full_slow[1]),
                    "{label} {op:?} full"
                );
                for active in [partial, Lane16::zero()] {
                    let (fast, slow) = run_both(op, &initial, active);
                    for r in [0usize, 1usize] {
                        assert_eq!(
                            bits(fast[r]),
                            bits(slow[r]),
                            "{label} {op:?} active {:?}",
                            bits(active)
                        );
                    }
                    for q in 0..4usize {
                        let want = if active.0[q].mask_any() {
                            full_fast[1].0[q]
                        } else {
                            initial[1].0[q]
                        };
                        assert_eq!(
                            fast[1].0[q].to_bits(),
                            want.to_bits(),
                            "{label} {op:?} quad {q}"
                        );
                    }
                }
            }
        }
        let initial: [Lane16; FAST_REG_CAP] =
            core::array::from_fn(|r| if r == 0 { edge_input } else { Lane16::zero() });
        let (sin, _) = run_both(Op::Sin { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let (cos, _) = run_both(Op::Cos { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let (exp, _) = run_both(Op::Exp { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let (exp2, _) = run_both(Op::Exp2 { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let (log, _) = run_both(Op::Log { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let (log2, _) = run_both(Op::Log2 { dst: 1, src: 0 }, &initial, Lane16::all_ones());
        let lane = |reg: &[Lane16; FAST_REG_CAP], i: usize| reg[1].to_array()[i];
        assert_eq!(lane(&sin, 0).to_bits(), (-0.0f32).to_bits());
        assert_eq!(lane(&sin, 1).to_bits(), 0.0f32.to_bits());
        for i in [8usize, 9, 10] {
            assert!(lane(&sin, i).is_nan(), "sin edge {i}");
            assert!(lane(&cos, i).is_nan(), "cos edge {i}");
        }
        assert_eq!(lane(&cos, 0), 1.0);
        assert_eq!(lane(&exp, 8), f32::INFINITY);
        assert_eq!(lane(&exp, 9), 0.0);
        assert!(lane(&exp, 10).is_nan());
        assert_eq!(lane(&exp2, 8), f32::INFINITY);
        assert_eq!(lane(&exp2, 9), 0.0);
        assert!(lane(&exp2, 10).is_nan());
        assert_eq!(lane(&exp2, 15), f32::INFINITY);
        for i in [0usize, 1] {
            assert_eq!(lane(&log, i), f32::NEG_INFINITY);
            assert_eq!(lane(&log2, i), f32::NEG_INFINITY);
        }
        for i in [2usize, 4, 9] {
            assert!(lane(&log, i).is_nan(), "log negative {i}");
            assert!(lane(&log2, i).is_nan(), "log2 negative {i}");
        }
        assert_eq!(lane(&log, 8), f32::INFINITY);
        assert_eq!(lane(&log2, 8), f32::INFINITY);
        assert!(lane(&log, 10).is_nan());
        assert!(lane(&log2, 10).is_nan());
        assert!(lane(&log, 5) < 0.0 && lane(&log2, 5) < 0.0);
        for i in 0..16usize {
            let s = lane(&sin, i);
            let c = lane(&cos, i);
            if s.is_finite() {
                assert!(s.abs() <= 1.0, "sin lane {i}");
                assert!(c.is_finite() && c.abs() <= 1.0, "cos lane {i}");
            }
        }
    }

    #[test]
    fn masked_clear_if_clears_only_active_condition_lanes() {
        let shader = shader(
            vec![
                Op::LoadInput { dst: 0, slot: 0 },
                Op::Gt { dst: 1, a: 0, b: 2 },
                Op::MaskedClearIf { dst: 3, cond: 1 },
                Op::StoreOutput { slot: 0, src: 3 },
            ],
            8,
            vec![(2, 0.0), (3, 0.5)],
        );
        let active = Lane16([
            Lane4::all_ones(),
            Lane4::zero(),
            Lane4::mask_from_bools([true, false, true, false]),
            Lane4::all_ones(),
        ]);
        let inputs = vec![lanes(|i| i as f32 - 7.5)];
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            active,
            &mut outputs,
        );
        let got = outputs[0][0].to_array();
        let bits_active = bits(active);
        let bits_cond = bits(inputs[0].gt(Lane16::splat_f32(0.0)));
        for lane in 0..16usize {
            let expected = match (bits_active[lane] != 0, bits_cond[lane] != 0) {
                (false, _) => 0.0,
                (true, true) => 0.0,
                (true, false) => 0.5,
            };
            assert_eq!(got[lane], expected, "lane {lane}");
        }
    }

    #[test]
    fn reduce_dot3_matches_the_scalar_max_of_dots() {
        for is_min in [false, true] {
            let (dir, base) = (0u16, 3u16);
            let mut ops: Vec<Op> = (0..12u16)
                .map(|r| Op::LoadInput { dst: r, slot: r })
                .collect();
            ops.push(Op::ReduceDot3 {
                dst: 20,
                dir,
                base,
                count: 3,
                is_min,
            });
            ops.push(Op::StoreOutput { slot: 0, src: 20 });
            let shader = shader(ops, 24, Vec::new());
            let inputs: Vec<Lane16> = (0..12)
                .map(|r: i32| lanes(move |i| ((i as i32 * 5 + r * 11) % 17) as f32 * 0.25 - 2.0))
                .collect();
            let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm = ShaderVm::new();
            vm.init_draw(&shader, &[], &NullSampler);
            vm.exec_fragment(
                &shader,
                &[],
                &NullSampler,
                &builtins(),
                &inputs,
                Lane16::all_ones(),
                &mut outputs,
            );
            let got = outputs[0][0].to_array();
            for (lane, got_lane) in got.iter().enumerate() {
                let mut expected = if is_min {
                    f32::INFINITY
                } else {
                    f32::NEG_INFINITY
                };
                for k in 0..3usize {
                    let d = (0..3)
                        .map(|c| {
                            inputs[c].to_array()[lane]
                                * inputs[base as usize + 3 * k + c].to_array()[lane]
                        })
                        .fold(0.0f32, |a, b| a + b);
                    expected = if is_min {
                        expected.min(d)
                    } else {
                        expected.max(d)
                    };
                }
                assert_eq!(*got_lane, expected, "lane {lane} is_min {is_min}");
            }
        }
    }

    #[test]
    fn arg_dot3_self_seeds_from_the_packed_base() {
        // `score == u16::MAX` seeds the search from the vec3 at `base` and scans `1..count`.
        let mut ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
        ];
        for k in 0..9u16 {
            ops.push(Op::LoadInput {
                dst: 3 + k,
                slot: 3 + k,
            });
        }
        ops.push(Op::ArgDot3 {
            dst: 20,
            dir: 0,
            base: 3,
            score: u16::MAX,
            count: 4,
            cmp: CmpOp::Gt,
        });
        for c in 0..3u16 {
            ops.push(Op::StoreOutput {
                slot: c,
                src: 20 + c,
            });
        }
        let seeded = shader(ops, 24, Vec::new());
        // The same search with an explicit seed vector and score, fed by a `Dot3`.
        let mut plain = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::LoadInput { dst: 2, slot: 2 },
        ];
        for k in 0..9u16 {
            plain.push(Op::LoadInput {
                dst: 3 + k,
                slot: 3 + k,
            });
        }
        plain.push(Op::Dot3 {
            dst: 19,
            a: 0,
            b: 3,
        });
        plain.push(Op::VecMov {
            count: 3,
            dst: 20,
            src: 3,
        });
        plain.push(Op::ArgDot3 {
            dst: 20,
            dir: 0,
            base: 6,
            score: 19,
            count: 3,
            cmp: CmpOp::Gt,
        });
        for c in 0..3u16 {
            plain.push(Op::StoreOutput {
                slot: c,
                src: 20 + c,
            });
        }
        let plain = shader(plain, 24, Vec::new());
        let inputs: Vec<Lane16> = (0..12)
            .map(|r: i32| lanes(move |i| ((i as i32 * 3 + r * 7) % 11) as f32 * 0.2 - 1.0))
            .collect();
        let mut a = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut b = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&seeded, &[], &NullSampler);
        vm.exec_fragment(
            &seeded,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut a,
        );
        let mut vm = ShaderVm::new();
        vm.init_draw(&plain, &[], &NullSampler);
        vm.exec_fragment(
            &plain,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut b,
        );
        for c in 0..3usize {
            assert_eq!(bits(a[0][c]), bits(b[0][c]), "channel {c}");
        }
    }

    #[test]
    fn arg_dot3_overlap_fallback_matches_scalar_reference() {
        // Overlapping `dst` forces `exec_arg_dot3_checked`; strict `>` keeps the first of
        // equal-dot candidates, and dead quads keep their prior destination lanes.
        let dir = lanes(|i| 1.0 + (i as f32) * 0.25);
        let b0 = [
            lanes(|i| 1.0 + (i % 3) as f32),
            lanes(|i| 2.0 + (i % 5) as f32),
            lanes(|_| 3.0),
        ];
        let b1 = [b0[1], b0[0], b0[2]];
        let b2 = [lanes(|_| 4.0), lanes(|_| 5.0), lanes(|_| 6.0)];
        let b3 = [lanes(|_| 5.0), lanes(|_| 4.0), lanes(|_| 6.0)];
        let mut inputs = vec![dir; 3];
        inputs.extend(b0);
        inputs.extend(b1);
        inputs.extend(b2);
        inputs.extend(b3);
        let active = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        for dst in [0u16, 2, 3, 5] {
            for count in [0u8, 1, 2, 4] {
                let mut ops: Vec<Op> = (0..inputs.len() as u16)
                    .map(|r| Op::LoadInput { dst: r, slot: r })
                    .collect();
                ops.push(Op::ArgDot3 {
                    dst,
                    dir: 0,
                    base: 3,
                    score: u16::MAX,
                    count,
                    cmp: CmpOp::Gt,
                });
                let (fast, slow) = run_ops_both(&ops, &inputs, active);
                for r in 0..inputs.len() {
                    assert_eq!(
                        bits(fast[r]),
                        bits(slow[r]),
                        "dst={dst} count={count} reg={r}"
                    );
                }
                for c in 0..3usize {
                    let want = arg_reference(&inputs, 3, count, active, c).to_array();
                    let got = fast[usize::from(dst) + c].to_array();
                    let initial = inputs[usize::from(dst) + c].to_array();
                    for lane in 0..16 {
                        let expected = if quad_live(active, lane) {
                            want[lane].to_bits()
                        } else {
                            initial[lane].to_bits()
                        };
                        assert_eq!(
                            got[lane].to_bits(),
                            expected,
                            "dst={dst} count={count} c={c} lane={lane}"
                        );
                    }
                }
            }
        }
    }

    fn out_slot(outputs: &[[Lane16; 4]; MAX_MRT_OUTPUTS], slot: usize) -> Lane16 {
        outputs[slot / 4][slot % 4]
    }

    #[test]
    fn fast_dot3_helpers_match_the_scalar_reference() {
        // NaN and repeated candidates make the tie rule observable; `best.max(dot)` must
        // choose exactly what the select it replaced chose.
        let inputs_for = |count: u8| -> Vec<Lane16> {
            (0..i32::from(3 * u16::from(count) + 3))
                .map(|r| {
                    lanes(move |i| {
                        if (i + r as usize).is_multiple_of(11) {
                            f32::NAN
                        } else if (i + r as usize).is_multiple_of(17) {
                            -0.0
                        } else {
                            ((i as i32 * 7 + r * 5) % 13) as f32 * 0.5 - 3.0
                        }
                    })
                })
                .collect()
        };
        let masks = [
            Lane16::all_ones(),
            lanes(|i| i as f32).lt(Lane16::splat_f32(7.0)),
            Lane16::zero(),
        ];
        for count in 1..=8u8 {
            let inputs = inputs_for(count);
            let n = inputs.len() as u16;
            for &active in &masks {
                for &is_min in &[false, true] {
                    let mut ops: Vec<Op> =
                        (0..n).map(|r| Op::LoadInput { dst: r, slot: r }).collect();
                    ops.push(Op::ReduceDot3 {
                        dst: 40,
                        dir: 0,
                        base: 3,
                        count,
                        is_min,
                    });
                    let (fast, slow) = run_ops_both(&ops, &inputs, active);
                    assert_eq!(bits(fast[40]), bits(slow[40]), "count={count} min={is_min}");
                    let want = reduce_reference(&inputs, 3, count, is_min, active);
                    assert_eq!(
                        bits(fast[40]),
                        bits(want),
                        "scalar count={count} min={is_min}"
                    );
                }
                let mut ops: Vec<Op> = (0..n).map(|r| Op::LoadInput { dst: r, slot: r }).collect();
                ops.push(Op::ArgDot3 {
                    dst: 40,
                    dir: 0,
                    base: 3,
                    score: u16::MAX,
                    count,
                    cmp: CmpOp::Gt,
                });
                let (fast, slow) = run_ops_both(&ops, &inputs, active);
                for c in 0..3usize {
                    assert_eq!(
                        bits(fast[40 + c]),
                        bits(slow[40 + c]),
                        "count={count} c={c}"
                    );
                    let want = arg_reference(&inputs, 3, count, active, c);
                    assert_eq!(bits(fast[40 + c]), bits(want), "scalar count={count} c={c}");
                }
            }
        }

        // Equal candidate blocks: a strict `>` keeps the first, so the result is the base.
        let base = lanes(|i| (i % 5) as f32 + 1.0);
        let dirs = [
            lanes(|i| i as f32 - 7.0),
            lanes(|i| 2.0 - i as f32),
            lanes(|i| (i % 3) as f32),
        ];
        let mut tie: Vec<Lane16> = dirs.to_vec();
        tie.extend(core::iter::repeat_n(base, 12));
        let mut ops: Vec<Op> = (0..15u16)
            .map(|r| Op::LoadInput { dst: r, slot: r })
            .collect();
        ops.push(Op::ArgDot3 {
            dst: 40,
            dir: 0,
            base: 3,
            score: u16::MAX,
            count: 4,
            cmp: CmpOp::Gt,
        });
        let (fast, _) = run_ops_both(&ops, &tie, Lane16::all_ones());
        for c in 0..3usize {
            assert_eq!(
                bits(fast[40 + c]),
                bits(base),
                "tie keeps the first candidate"
            );
        }
    }

    #[test]
    fn masked_alu_and_vec_un_match_lane_helpers() {
        // Cold-helper coverage: masked writes keep inactive lanes and `VecUn` maps every lane.
        let ops = vec![
            Op::MaskedSub {
                dst: 10,
                a: 0,
                b: 1,
            },
            Op::MaskedMul {
                dst: 11,
                a: 1,
                b: 2,
            },
            Op::MaskedMulAdd {
                dst: 12,
                a: 0,
                b: 1,
                c: 2,
            },
            Op::VecMaskedFmaddS {
                count: 3,
                dst: 20,
                a: 0,
                s: 2,
                c: 3,
            },
            Op::VecUn {
                op: VecUnOp::Neg,
                count: 3,
                dst: 30,
                src: 0,
            },
            Op::VecUn {
                op: VecUnOp::Abs,
                count: 2,
                dst: 33,
                src: 4,
            },
            Op::VecUn {
                op: VecUnOp::Sqrt,
                count: 1,
                dst: 35,
                src: 5,
            },
            Op::VecUn {
                op: VecUnOp::Floor,
                count: 1,
                dst: 36,
                src: 6,
            },
            Op::VecUn {
                op: VecUnOp::Fract,
                count: 1,
                dst: 37,
                src: 7,
            },
        ];
        let mut ops = ops;
        let sources = [10u16, 11, 12, 20, 21, 22, 30, 31, 32, 33, 34, 35, 36, 37];
        for (slot, src) in (0u16..).zip(sources) {
            ops.push(Op::StoreOutput { slot, src });
        }
        let consts = vec![
            (0, 2.0),
            (1, 3.0),
            (2, 0.5),
            (3, 4.0),
            (4, -1.5),
            (5, 9.0),
            (6, 7.0),
            (7, 0.25),
            (10, 100.0),
            (11, 200.0),
            (12, 300.0),
            (20, 400.0),
            (21, 500.0),
            (22, 600.0),
        ];
        let first = Lane16([
            Lane4::mask_from_bools([true, true, true, false]),
            Lane4::mask_from_bools([false, true, false, false]),
            Lane4::mask_from_bools([false, true, false, false]),
            Lane4::mask_from_bools([false, false, false, true]),
        ]);
        let second = Lane16::all_ones().andnot(first);
        let stores: Vec<Op> = ops
            .iter()
            .copied()
            .filter(|op| matches!(op, Op::StoreOutput { .. }))
            .collect();
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        let masked = shader(ops, 32, consts);
        vm.init_draw(&masked, &[], &NullSampler);
        vm.exec_fragment(
            &masked,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            first,
            &mut outputs,
        );
        // A second batch reads the registers the first one left, so the lanes the masked ops
        // skipped still hold their constants.
        let stores = shader(stores, 32, Vec::new());
        vm.exec_fragment(
            &stores,
            &[],
            &NullSampler,
            &builtins(),
            &[],
            second,
            &mut outputs,
        );
        let computed = [-1.0f32, 1.5, 6.5, 5.0, 0.0, 9.25];
        let kept = [100.0f32, 200.0, 300.0, 400.0, 500.0, 600.0];
        let first_bits = bits(first);
        for (slot, (value, old)) in computed.iter().zip(kept).enumerate() {
            let got = out_slot(&outputs, slot).to_array();
            for lane in 0..16usize {
                let expected = if first_bits[lane] != 0 { *value } else { old };
                assert_eq!(got[lane], expected, "slot {slot} lane {lane}");
            }
        }
        let unmasked = [-2.0f32, -3.0, -0.5, 1.5, 9.0, 3.0, 7.0, 0.25];
        for (i, value) in unmasked.iter().enumerate() {
            let got = out_slot(&outputs, 6 + i).to_array();
            for (lane, actual) in got.iter().enumerate() {
                assert_eq!(*actual, *value, "slot {} lane {lane}", 6 + i);
            }
        }
    }

    #[test]
    fn vec_un_transcendentals_skip_dead_quads() {
        // Dead quads keep their previous register value instead of paying for the transcendental.
        let active = Lane16([
            Lane4::mask_from_bools([true, true, true, false]),
            Lane4::zero(),
            Lane4::all_ones(),
            Lane4::zero(),
        ]);
        let mut regs = [Lane16::zero(); 4];
        regs[0] = Lane16::splat_f32(0.5);
        regs[1] = Lane16::splat_f32(7.0);
        regs[2] = Lane16::splat_f32(9.0);
        super::exec_vec_un_math(&mut SliceRegs(&mut regs), VecUnOp::Sin, 1, 1, 0, &active);
        super::exec_vec_un_math(&mut SliceRegs(&mut regs), VecUnOp::Exp, 1, 2, 0, &active);
        let sin = regs[1].to_array();
        let exp = regs[2].to_array();
        let want_sin = Lane4::splat_f32(0.5).sin().to_f32s()[0].to_bits();
        let want_exp = Lane4::splat_f32(0.5).exp().to_f32s()[0].to_bits();
        let active_bits = bits(active);
        for q in 0..4usize {
            let live_quad = (0..4).any(|l| active_bits[q * 4 + l] != 0);
            for l in 0..4usize {
                let lane = q * 4 + l;
                if live_quad {
                    assert_eq!(sin[lane].to_bits(), want_sin, "sin lane {lane}");
                    assert_eq!(exp[lane].to_bits(), want_exp, "exp lane {lane}");
                } else {
                    assert_eq!(sin[lane], 7.0, "sin dead lane {lane}");
                    assert_eq!(exp[lane], 9.0, "exp dead lane {lane}");
                }
            }
        }
    }

    #[test]
    fn vec_bin_sub_r_and_step_are_alias_and_mask_exact() {
        // `SubR` is `s - x` and `Step` is `x >= edge ? 1 : 0`; both must hold when `dst` aliases
        // the source range and when only part of the lanes are active (these ops are unmasked).
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        let edge = lanes(|i| [1.0, -1.0, f32::NAN, 0.5][i % 4]);
        let step_want = [0.0f32, 1.0, 0.0, 1.0];
        for active in [Lane16::all_ones(), partial] {
            let mut initial = [Lane16::zero(); FAST_REG_CAP];
            initial[1] = Lane16::splat_f32(10.0);
            initial[2] = lanes(|i| [-2.0, 3.5, -0.25, 4.0][i % 4]);
            let op = Op::VecBinS {
                op: VecBinOp::SubR,
                count: 3,
                dst: 2,
                a: 2,
                s: 1,
            };
            let (fast, slow) = run_both(op, &initial, active);
            for (fast, slow) in fast.iter().zip(&slow) {
                assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
            }
            let got = fast[2].to_array();
            assert_eq!(got[..4], [12.0, 6.5, 10.25, 6.0], "{op:?}");

            initial[3] = edge;
            initial[6] = Lane16::splat_f32(0.5);
            let op = Op::VecBin {
                op: VecBinOp::Step,
                count: 3,
                dst: 3,
                a: 3,
                b: 6,
            };
            let (fast, slow) = run_both(op, &initial, active);
            for (fast, slow) in fast.iter().zip(&slow) {
                assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
            }
            let got = fast[3].to_array();
            assert_eq!(got[..4], step_want, "{op:?}");

            initial[1] = Lane16::splat_f32(0.5);
            let op = Op::VecBinS {
                op: VecBinOp::Step,
                count: 3,
                dst: 3,
                a: 3,
                s: 1,
            };
            let (fast, slow) = run_both(op, &initial, active);
            for (fast, slow) in fast.iter().zip(&slow) {
                assert_eq!(bits(*fast), bits(*slow), "{op:?} aliasing");
            }
            let got = fast[3].to_array();
            assert_eq!(got[..4], step_want, "{op:?}");
        }
    }

    #[test]
    fn vec_un_math_matches_lane_math_under_partial_masks() {
        // Every heavy `VecUn` updates each live quad from its own `Lane4` and leaves a dead quad
        // at its previous value, whatever the active mask.
        let masks = [
            Lane16::all_ones(),
            Lane16([
                Lane4::mask_from_bools([true, true, true, false]),
                Lane4::zero(),
                Lane4::all_ones(),
                Lane4::mask_from_bools([false, true, false, true]),
            ]),
        ];
        let src = lanes(|i| 0.125 * (i as f32 + 1.0));
        for op in [VecUnOp::Sin, VecUnOp::Cos, VecUnOp::Exp, VecUnOp::Exp2] {
            for active in masks {
                let mut regs = [Lane16::zero(); 4];
                regs[0] = src;
                regs[1] = Lane16::splat_f32(-3.0);
                super::exec_vec_un_math(&mut SliceRegs(&mut regs), op, 1, 1, 0, &active);
                let got = regs[1].to_array();
                let active_bits = bits(active);
                for q in 0..4usize {
                    let live = (0..4).any(|l| active_bits[q * 4 + l] != 0);
                    let want = match op {
                        VecUnOp::Sin => src.0[q].sin(),
                        VecUnOp::Cos => src.0[q].cos(),
                        VecUnOp::Exp => src.0[q].exp(),
                        _ => src.0[q].exp2(),
                    }
                    .to_f32s();
                    for (l, &expected) in want.iter().enumerate() {
                        let lane = q * 4 + l;
                        if live {
                            let got_bits = got[lane].to_bits();
                            assert_eq!(got_bits, expected.to_bits(), "{op:?} lane {lane}");
                        } else {
                            assert_eq!(got[lane], -3.0, "{op:?} dead lane {lane}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn loop_entry_and_end_match_lane_semantics() {
        // Two counters over `while (x < 8) { count += 1; x += 8; }`, one per loop entry form.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoopLt {
                a: 0,
                b: 1,
                exit: 5,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 3,
            },
            Op::MaskedAdd { dst: 0, a: 0, b: 2 },
            Op::LoopEnd { target: 1 },
            Op::StoreOutput { slot: 0, src: 10 },
            Op::LoadInput { dst: 4, slot: 0 },
            Op::Lt { dst: 5, a: 4, b: 1 },
            Op::LoopPush { cond: 5, exit: 12 },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 3,
            },
            Op::MaskedAdd { dst: 4, a: 4, b: 2 },
            Op::LoopEnd { target: 7 },
            Op::StoreOutput { slot: 1, src: 11 },
        ];
        let consts = vec![(1, 8.0), (2, 8.0), (3, 1.0)];
        let inputs = vec![lanes(|i| i as f32)];
        let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let fast_shader = shader(ops.clone(), 16, consts.clone());
        let mut vm = ShaderVm::new();
        vm.init_draw(&fast_shader, &[], &NullSampler);
        vm.exec_fragment(
            &fast_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut fast,
        );
        let slow_shader = shader(ops, 300, consts);
        let mut vm = ShaderVm::new();
        vm.init_draw(&slow_shader, &[], &NullSampler);
        vm.exec_fragment(
            &slow_shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut slow,
        );
        for lane in 0..16usize {
            let expected = if lane < 8 { 1.0 } else { 0.0 };
            assert_eq!(fast[0][0].to_array()[lane], expected, "loopLt lane {lane}");
            assert_eq!(
                fast[0][1].to_array()[lane],
                expected,
                "loopPush lane {lane}"
            );
        }
        // The outlined helper takes a slice, so both register views must agree.
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(
                    bits(fast[slot][lane]),
                    bits(slow[slot][lane]),
                    "slot {slot} lane {lane}"
                );
            }
        }
    }

    #[test]
    fn mask_else_and_exit_if_match_lane_semantics() {
        // `if (x < 8) then += 1; else += 1;` then two early-exit blocks retire the taken lanes.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Lt { dst: 8, a: 0, b: 1 },
            Op::MaskPush { cond: 8, skip: 6 },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 2,
            },
            Op::MaskElse { skip: 6 },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 2,
            },
            Op::MaskPop,
            Op::Eq { dst: 9, a: 0, b: 0 },
            Op::ExitIf {
                cond: 8,
                flag: 9,
                skip: 12,
            },
            Op::MaskedAdd {
                dst: 12,
                a: 12,
                b: 2,
            },
            Op::EndIfExit { flag: 9, skip: 12 },
            Op::MaskedAdd {
                dst: 13,
                a: 13,
                b: 2,
            },
            Op::MaskPop,
            Op::Eq {
                dst: 14,
                a: 0,
                b: 0,
            },
            Op::ExitIfCmp {
                op: CmpOp::Ge,
                a: 0,
                b: 1,
                flag: 14,
                skip: 18,
            },
            Op::MaskedAdd {
                dst: 15,
                a: 15,
                b: 2,
            },
            Op::EndIfExit { flag: 14, skip: 18 },
            Op::MaskedAdd {
                dst: 16,
                a: 16,
                b: 2,
            },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
            Op::StoreOutput { slot: 3, src: 13 },
            Op::StoreOutput { slot: 4, src: 15 },
            Op::StoreOutput { slot: 5, src: 16 },
            Op::StoreOutput { slot: 6, src: 9 },
            Op::StoreOutput { slot: 7, src: 14 },
        ];
        let shader = shader(ops, 32, vec![(1, 8.0), (2, 1.0)]);
        let inputs = vec![lanes(|i| i as f32)];
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins(),
            &inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        for lane in 0..16usize {
            let low = lane < 8;
            let got: Vec<f32> = (0..8)
                .map(|slot| out_slot(&outputs, slot).to_array()[lane])
                .collect();
            assert_eq!(got[0], if low { 1.0 } else { 0.0 }, "then lane {lane}");
            assert_eq!(got[1], if low { 0.0 } else { 1.0 }, "else lane {lane}");
            assert_eq!(
                got[2],
                if low { 0.0 } else { 1.0 },
                "exitIf body lane {lane}"
            );
            assert_eq!(got[3], 0.0, "exitIf tail lane {lane}");
            assert_eq!(
                got[4],
                if low { 1.0 } else { 0.0 },
                "exitIfCmp body lane {lane}"
            );
            assert_eq!(got[5], 0.0, "exitIfCmp tail lane {lane}");
            assert_eq!(got[6], 0.0, "exitIf flag lane {lane}");
            assert_eq!(got[7], 0.0, "exitIfCmp flag lane {lane}");
        }
    }

    #[test]
    fn indexed_loads_match_across_fast_and_slow_paths() {
        // The `LoadUniformIndexed`/`LoadRegIndexed` fast tags must reproduce the wide
        // `exec_indexed` gather bit for bit for uniform, divergent, out-of-range, negative,
        // fractional and NaN indices, at both a unit and a strided array stride.
        let uniforms: Vec<f32> = (0..48).map(|i| i as f32 * 0.25 - 3.0).collect();
        let mut ops = vec![Op::LoadInput { dst: 0, slot: 0 }];
        for k in 0..8u16 {
            ops.push(Op::LoadInput {
                dst: 10 + k,
                slot: 1 + k,
            });
        }
        ops.push(Op::LoadUniformIndexed {
            dst: 1,
            base: 0,
            idx: 0,
            stride: 1,
            len: 8,
        });
        ops.push(Op::LoadRegIndexed {
            dst: 2,
            base: 10,
            idx: 0,
            stride: 1,
            len: 8,
        });
        ops.push(Op::LoadUniformIndexed {
            dst: 3,
            base: 2,
            idx: 0,
            stride: 2,
            len: 4,
        });
        ops.push(Op::LoadRegIndexed {
            dst: 4,
            base: 10,
            idx: 0,
            stride: 2,
            len: 4,
        });
        for (slot, src) in (0u16..).zip([1u16, 2, 3, 4]) {
            ops.push(Op::StoreOutput { slot, src });
        }
        // Negative control: all four indexed ops must take the fast tags, not `Tag::Slow`.
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&ops, &mut compiled));
        for (k, tag) in [
            (9usize, fast_op::Tag::LoadUniformIndexed),
            (10, fast_op::Tag::LoadRegIndexed),
            (11, fast_op::Tag::LoadUniformIndexed),
            (12, fast_op::Tag::LoadRegIndexed),
        ] {
            assert_eq!(compiled[k].tag(), tag, "op {k}");
        }
        let inputs: Vec<Lane16> = core::iter::once(lanes(|_| 0.0))
            .chain((0..8).map(|r: i32| lanes(move |i| (i as i32 + r * 5) as f32 * 0.5 - 2.0)))
            .collect();
        let patterns: [[f32; 16]; 8] = [
            [3.0; 16],
            core::array::from_fn(|i| (i % 5) as f32),
            [1000.0; 16],
            [-7.0; 16],
            [2.75; 16],
            [f32::NAN; 16],
            [f32::INFINITY; 16],
            core::array::from_fn(|i| {
                [
                    f32::NAN,
                    -3.5,
                    0.0,
                    2.9,
                    6.0,
                    f32::INFINITY,
                    1.5,
                    -0.0,
                    3.0,
                    3.0,
                    3.0,
                    3.0,
                    3.0,
                    3.0,
                    3.0,
                    3.0,
                ][i]
            }),
        ];
        for pattern in patterns {
            let mut case = inputs.clone();
            case[0] = Lane16::from_array(pattern);
            let fast_shader = shader(ops.clone(), 32, Vec::new());
            let slow_shader = shader(ops.clone(), 300, Vec::new());
            let mut fast = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut slow = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut vm = ShaderVm::new();
            vm.init_draw(&fast_shader, &uniforms, &NullSampler);
            vm.exec_fragment(
                &fast_shader,
                &uniforms,
                &NullSampler,
                &builtins(),
                &case,
                Lane16::all_ones(),
                &mut fast,
            );
            let mut vm = ShaderVm::new();
            vm.init_draw(&slow_shader, &uniforms, &NullSampler);
            vm.exec_fragment(
                &slow_shader,
                &uniforms,
                &NullSampler,
                &builtins(),
                &case,
                Lane16::all_ones(),
                &mut slow,
            );
            for slot in 0..4usize {
                assert_eq!(
                    bits(out_slot(&fast, slot)),
                    bits(out_slot(&slow, slot)),
                    "slot {slot}"
                );
            }
        }
    }

    #[test]
    fn fast_sample2d_matches_exec_sample_for_overlap_and_dead_quads() {
        // The direct-into-registers `Tag::Sample2D` path must match `exec_sample` for a live
        // batch, a partially active batch whose dead quads keep their old values, and a `u`
        // that overlaps the output window.
        let cases = [
            Op::Sample2D {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
            },
            Op::Sample2D {
                dst: 10,
                sampler: 0,
                u: 10,
                v: 11,
            },
            Op::Sample2D {
                dst: 0,
                sampler: 0,
                u: 11,
                v: 10,
            },
        ];
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        let initial: [Lane16; FAST_REG_CAP] =
            core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
        let sampler = NullSampler;
        let ctx = Ctx {
            uniforms: &[],
            samplers: &sampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        for op in cases {
            for active in [Lane16::all_ones(), partial] {
                let mut expected = initial;
                exec_sample(&mut expected, &ctx, &active, op);
                let mut actual = initial;
                let mut compiled = Vec::new();
                assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
                assert_eq!(compiled[0].tag(), fast_op::Tag::Sample2D, "{op:?}");
                let mut vert = [Lane16::zero(); 4];
                let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
                let mut outs = Outs {
                    vert: Some(&mut vert),
                    frag: Some(&mut frag),
                };
                fast_op::run(
                    &compiled,
                    &[op],
                    FastRegs(&mut actual),
                    &mut LaneMasks::new(),
                    &ctx,
                    &mut outs,
                    active,
                );
                for (a, e) in actual.into_iter().zip(expected) {
                    assert_eq!(bits(a), bits(e), "{op:?}");
                }
            }
        }
    }

    /// Sampler that echoes its inputs, so a test can see exactly which texels the VM fetched.
    struct EchoSampler;

    impl TextureSampler for EchoSampler {
        fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            [u, v, u, v]
        }

        fn sample_2d_lod(&self, _sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            [u, v, lod, u.add(v).add(lod)]
        }

        fn sample_cube(&self, _sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            [x, y, z, x]
        }

        fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
            [x, y, lod, x.mul(y).add(lod)]
        }

        fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
            (8.0, 8.0)
        }
    }

    /// Runs one fragment shader and returns its outputs plus the lanes that survived.
    fn run_fragment(
        shader: &CompiledShader,
        inputs: &[Lane16],
        active: Lane16,
    ) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
        let mut out = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut vm = ShaderVm::new();
        vm.init_draw(shader, &[], &NullSampler);
        let mask = vm.exec_fragment(
            shader,
            &[],
            &NullSampler,
            &builtins(),
            inputs,
            active,
            &mut out,
        );
        (out, mask)
    }

    /// One control-flow program: its ops, constant table and register count.
    type ControlFlowProgram = (Vec<Op>, Vec<(u16, f32)>, usize);

    /// The loop and early-exit programs the control-flow tests share.
    fn control_flow_programs() -> [ControlFlowProgram; 2] {
        let loop_ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoopLt {
                a: 0,
                b: 1,
                exit: 5,
            },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 3,
            },
            Op::MaskedAdd { dst: 0, a: 0, b: 2 },
            Op::LoopEnd { target: 1 },
            Op::StoreOutput { slot: 0, src: 10 },
            Op::LoadInput { dst: 4, slot: 0 },
            Op::Lt { dst: 5, a: 4, b: 1 },
            Op::LoopPush { cond: 5, exit: 12 },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 3,
            },
            Op::MaskedAdd { dst: 4, a: 4, b: 2 },
            Op::LoopEnd { target: 7 },
            Op::StoreOutput { slot: 1, src: 11 },
        ];
        let exit_ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Lt { dst: 8, a: 0, b: 1 },
            Op::MaskPush { cond: 8, skip: 6 },
            Op::MaskedAdd {
                dst: 10,
                a: 10,
                b: 2,
            },
            Op::MaskElse { skip: 6 },
            Op::MaskedAdd {
                dst: 11,
                a: 11,
                b: 2,
            },
            Op::MaskPop,
            Op::Eq { dst: 9, a: 0, b: 0 },
            Op::ExitIf {
                cond: 8,
                flag: 9,
                skip: 12,
            },
            Op::MaskedAdd {
                dst: 12,
                a: 12,
                b: 2,
            },
            Op::EndIfExit { flag: 9, skip: 12 },
            Op::MaskedAdd {
                dst: 13,
                a: 13,
                b: 2,
            },
            Op::MaskPop,
            Op::Eq {
                dst: 14,
                a: 0,
                b: 0,
            },
            Op::ExitIfCmp {
                op: CmpOp::Ge,
                a: 0,
                b: 1,
                flag: 14,
                skip: 18,
            },
            Op::MaskedAdd {
                dst: 15,
                a: 15,
                b: 2,
            },
            Op::EndIfExit { flag: 14, skip: 18 },
            Op::MaskedAdd {
                dst: 16,
                a: 16,
                b: 2,
            },
            Op::MaskPop,
            Op::StoreOutput { slot: 0, src: 10 },
            Op::StoreOutput { slot: 1, src: 11 },
            Op::StoreOutput { slot: 2, src: 12 },
            Op::StoreOutput { slot: 3, src: 13 },
            Op::StoreOutput { slot: 4, src: 15 },
            Op::StoreOutput { slot: 5, src: 16 },
            Op::StoreOutput { slot: 6, src: 9 },
            Op::StoreOutput { slot: 7, src: 14 },
        ];
        [
            (loop_ops, vec![(1, 8.0), (2, 8.0), (3, 1.0)], 16),
            (exit_ops, vec![(1, 8.0), (2, 1.0)], 32),
        ]
    }

    #[test]
    fn lowered_control_flow_runs_without_the_wide_stream() {
        // `LoopLt`/`ExitIfCmp` and the rest of the control set have inline bodies, so a lowered
        // stream must reproduce the wide interpreter with an empty `slow_ops` slice.
        for (ops, consts, _) in control_flow_programs() {
            let lowered = fast_op::try_lower(&ops).expect("control flow lowers");
            assert_eq!(lowered.len(), ops.len());
            let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
            let mut slow_regs = fast_regs;
            for &(reg, value) in &consts {
                fast_regs[usize::from(reg)] = Lane16::splat_f32(value);
                slow_regs[usize::from(reg)] = Lane16::splat_f32(value);
            }
            let inputs = vec![lanes(|i| i as f32)];
            let ctx = Ctx {
                uniforms: &[],
                samplers: &NullSampler,
                builtins: &[],
                inputs: &inputs,
                const_pool: &[],
                fragment: true,
                deriv_scale: 1.0,
            };
            let active = Lane16::all_ones();
            let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut slow_frag = fast_frag;
            let mut fast_out = Outs {
                vert: None,
                frag: Some(&mut fast_frag),
            };
            let mut slow_out = Outs {
                vert: None,
                frag: Some(&mut slow_frag),
            };
            let fast_mask = fast_op::run(
                &lowered,
                &[],
                FastRegs(&mut fast_regs),
                &mut LaneMasks::new(),
                &ctx,
                &mut fast_out,
                active,
            );
            let slow_mask = run_slow(
                SliceRegs(&mut slow_regs),
                &mut LaneMasks::new(),
                &ctx,
                &mut slow_out,
                &ops,
                active,
            );
            for (fast, slow) in fast_regs.into_iter().zip(slow_regs) {
                assert_eq!(bits(fast), bits(slow));
            }
            assert_eq!(bits(fast_mask), bits(slow_mask));
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4usize {
                    assert_eq!(bits(fast_frag[slot][lane]), bits(slow_frag[slot][lane]));
                }
            }
        }
    }

    #[test]
    fn compact_for_program_keeps_fragment_results_bit_identical() {
        let inputs = vec![lanes(|i| i as f32)];
        let masked_ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Lt { dst: 1, a: 0, b: 2 },
            Op::MaskPush { cond: 1, skip: 8 },
            Op::MaskedSub { dst: 4, a: 0, b: 2 },
            Op::MaskedMul { dst: 5, a: 0, b: 3 },
            Op::MaskedMulAdd {
                dst: 6,
                a: 0,
                b: 3,
                c: 2,
            },
            Op::VecMaskedFmaddS {
                count: 2,
                dst: 4,
                a: 4,
                s: 3,
                c: 2,
            },
            Op::MaskPop,
            Op::ReturnVec4 { src: 4 },
        ];
        let mut programs = control_flow_programs().to_vec();
        programs.push((masked_ops, vec![(2, 3.0), (3, 0.5)], 16));
        for (ops, consts, num_regs) in programs {
            let len = ops.len();
            let mut raw = shader(ops, num_regs, consts);
            raw.reflection
                .attributes
                .push(crate::shader::ir::AttribDesc {
                    name: "a_pos".into(),
                    location: Some(0),
                    ty: crate::shader::ir::GlType::Vec4,
                    slot_start: 0,
                });
            assert!(raw.fast_ops.is_none(), "a hand-built shader starts wide");
            assert_eq!(raw.op_count(), len);
            let before = run_fragment(&raw, &inputs, Lane16::all_ones());
            let wide_bytes = raw.compiled_op_bytes();
            let mut compacted = raw.clone();
            compacted.compact_for_program();
            assert!(compacted.fast_ops.is_some(), "every op here packs");
            assert!(compacted.ops.is_empty(), "the wide stream is dropped");
            assert_eq!(
                compacted.op_count(),
                len,
                "the op count survives compaction"
            );
            assert!(
                compacted.compiled_op_bytes() < wide_bytes,
                "8 B/op beats 12 B/op"
            );
            assert!(
                compacted.reflection.attributes.is_empty(),
                "link-only tables go"
            );
            let after = run_fragment(&compacted, &inputs, Lane16::all_ones());
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4usize {
                    assert_eq!(
                        bits(before.0[slot][lane]),
                        bits(after.0[slot][lane]),
                        "{slot}"
                    );
                }
            }
            assert_eq!(
                bits(before.1),
                bits(after.1),
                "the surviving mask must match"
            );
        }
    }

    #[test]
    fn compact_for_program_keeps_the_wide_stream_for_cold_ops() {
        // Negative control: `Sign` reaches `Tag::RareMath`, which re-reads the original op, and a
        // register file past `FAST_REG_CAP` cannot use the fixed path either.
        let inputs = vec![lanes(|i| i as f32)];
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Sign { dst: 4, src: 0 },
            Op::ReturnVec4 { src: 4 },
        ];
        let mut cold = shader(ops, 8, Vec::new());
        let before = run_fragment(&cold, &inputs, Lane16::all_ones());
        cold.compact_for_program();
        assert!(cold.fast_ops.is_none(), "a cold op keeps the wide stream");
        assert_eq!(cold.op_count(), 3);
        let after = run_fragment(&cold, &inputs, Lane16::all_ones());
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(bits(before.0[slot][lane]), bits(after.0[slot][lane]));
            }
        }
        assert_eq!(bits(before.1), bits(after.1));

        let mut wide = shader(vec![Op::Mov { dst: 1, src: 0 }], 300, Vec::new());
        wide.compact_for_program();
        assert!(
            wide.fast_ops.is_none(),
            "past the register cap the stream stays wide"
        );
        assert_eq!(wide.op_count(), 1);
    }

    #[test]
    fn compact_for_program_compacts_mod() {
        // `Mod` has a direct four-quad body in the packed interpreter, so it must lower like
        // `FloorMod` and keep the bit-exact result.
        let inputs = vec![lanes(|i| (i as f32) * 0.75 - 3.0)];
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Mod { dst: 4, a: 0, b: 2 },
            Op::ReturnVec4 { src: 4 },
        ];
        let mut compacted = shader(ops, 8, vec![(2, 3.0)]);
        let before = run_fragment(&compacted, &inputs, Lane16::all_ones());
        compacted.compact_for_program();
        let fast = compacted.fast_ops.as_deref().expect("Mod compacts");
        assert!(
            fast.iter().any(|op| op.tag() == fast_op::Tag::Mod),
            "{fast:?}"
        );
        assert!(compacted.ops.is_empty(), "the wide stream is dropped");
        assert_eq!(compacted.op_count(), 3);
        let after = run_fragment(&compacted, &inputs, Lane16::all_ones());
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(bits(before.0[slot][lane]), bits(after.0[slot][lane]));
            }
        }
        assert_eq!(bits(before.1), bits(after.1));
    }

    #[test]
    fn fast_sample_lod_and_texel_fetch_match_exec_sample() {
        // The direct `Tag::Sample2DLod`/`Tag::TexelFetch2D` writes must match `exec_sample` for a
        // live batch, a partially active batch, an input inside the output window, and a window
        // that does not fit the packed form.
        let cases = [
            Op::Sample2DLod {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            Op::Sample2DLod {
                dst: 10,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            Op::Sample2DLod {
                dst: 11,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            Op::Sample2DLod {
                dst: 253,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            Op::TexelFetch2D {
                dst: 0,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
            Op::TexelFetch2D {
                dst: 12,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
            Op::TexelFetch2D {
                dst: 0,
                sampler: 0,
                x: 253,
                y: 11,
                lod: 12,
            },
            Op::TexelFetch2D {
                dst: 253,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
        ];
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
        let initial: [Lane16; FAST_REG_CAP] =
            core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
        let sampler = EchoSampler;
        let ctx = Ctx {
            uniforms: &[],
            samplers: &sampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        for op in cases {
            for active in [Lane16::all_ones(), partial] {
                let mut expected = initial;
                exec_sample(&mut expected, &ctx, &active, op);
                let mut actual = initial;
                let mut compiled = Vec::new();
                assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
                let want = match op {
                    Op::Sample2DLod { dst, .. } if dst < FAST_REG_CAP as u16 - 3 => {
                        fast_op::Tag::Sample2DLod
                    }
                    Op::TexelFetch2D { dst, .. } if dst < FAST_REG_CAP as u16 - 3 => {
                        fast_op::Tag::TexelFetch2D
                    }
                    _ => fast_op::Tag::Sample,
                };
                assert_eq!(compiled[0].tag(), want, "{op:?}");
                let mut vert = [Lane16::zero(); 4];
                let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
                let mut outs = Outs {
                    vert: Some(&mut vert),
                    frag: Some(&mut frag),
                };
                fast_op::run(
                    &compiled,
                    &[op],
                    FastRegs(&mut actual),
                    &mut LaneMasks::new(),
                    &ctx,
                    &mut outs,
                    active,
                );
                for (a, e) in actual.into_iter().zip(expected) {
                    assert_eq!(bits(a), bits(e), "{op:?}");
                }
            }
        }
    }

    /// Sampler that counts 16-wide vs per-quad calls and fills active lanes from its inputs.
    struct CountingSampler {
        batch_2d: core::cell::Cell<u32>,
        quad_2d: core::cell::Cell<u32>,
        batch_lod: core::cell::Cell<u32>,
        quad_lod: core::cell::Cell<u32>,
        batch_fetch: core::cell::Cell<u32>,
        quad_fetch: core::cell::Cell<u32>,
        batch_shadow: core::cell::Cell<u32>,
    }

    impl CountingSampler {
        fn new() -> Self {
            Self {
                batch_2d: core::cell::Cell::new(0),
                quad_2d: core::cell::Cell::new(0),
                batch_lod: core::cell::Cell::new(0),
                quad_lod: core::cell::Cell::new(0),
                batch_fetch: core::cell::Cell::new(0),
                quad_fetch: core::cell::Cell::new(0),
                batch_shadow: core::cell::Cell::new(0),
            }
        }
    }

    fn counted_batch(active: &Lane16, sum: Lane16) -> [Lane16; 4] {
        core::array::from_fn(|c| {
            Lane16::select(
                *active,
                sum.add(Lane16::splat_f32(c as f32)),
                Lane16::splat_f32(-999.0),
            )
        })
    }

    impl TextureSampler for CountingSampler {
        fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            self.quad_2d.set(self.quad_2d.get() + 1);
            [u, v, u.add(v), Lane4::splat_f32(1.0)]
        }

        fn sample_2d_lod(&self, _sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.quad_lod.set(self.quad_lod.get() + 1);
            [u, v, lod, Lane4::splat_f32(1.0)]
        }

        fn sample_cube(&self, _sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            [x, y, z, Lane4::splat_f32(1.0)]
        }

        fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.quad_fetch.set(self.quad_fetch.get() + 1);
            [x, y, lod, Lane4::splat_f32(1.0)]
        }

        fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
            (1.0, 1.0)
        }

        fn sample_2d_16(
            &self,
            _sampler: u8,
            u: &Lane16,
            v: &Lane16,
            active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.batch_2d.set(self.batch_2d.get() + 1);
            *out = counted_batch(active, u.add(*v));
        }

        fn sample_2d_lod_16(
            &self,
            _sampler: u8,
            u: &Lane16,
            v: &Lane16,
            lod: &Lane16,
            active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.batch_lod.set(self.batch_lod.get() + 1);
            *out = counted_batch(active, u.add(*v).add(*lod));
        }

        fn texel_fetch_2d_16(
            &self,
            _sampler: u8,
            x: &Lane16,
            y: &Lane16,
            lod: &Lane16,
            active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.batch_fetch.set(self.batch_fetch.get() + 1);
            *out = counted_batch(active, x.add(*y).add(*lod));
        }

        fn sample_2d_shadow_16(
            &self,
            _slot: usize,
            u: &Lane16,
            v: &Lane16,
            ref_z: &Lane16,
            active: &Lane16,
        ) -> Lane16 {
            self.batch_shadow.set(self.batch_shadow.get() + 1);
            Lane16::select(*active, u.add(*v).add(*ref_z), Lane16::splat_f32(-999.0))
        }
    }

    fn run_fast_sampler(
        op: Op,
        initial: &[Lane16; FAST_REG_CAP],
        active: Lane16,
        sampler: &CountingSampler,
    ) -> [Lane16; FAST_REG_CAP] {
        let ctx = Ctx {
            uniforms: &[],
            samplers: sampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
        let mut actual = *initial;
        let mut vert = [Lane16::zero(); 4];
        let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut outs = Outs {
            vert: Some(&mut vert),
            frag: Some(&mut frag),
        };
        fast_op::run(
            &compiled,
            &[op],
            FastRegs(&mut actual),
            &mut LaneMasks::new(),
            &ctx,
            &mut outs,
            active,
        );
        actual
    }

    fn partial_sampler_state() -> ([Lane16; FAST_REG_CAP], Lane16) {
        let active_lanes = [
            true, false, true, false, false, true, false, true, false, false, false, false, true,
            true, false, false,
        ];
        let active = Lane16([
            Lane4::mask_from_bools([
                active_lanes[0],
                active_lanes[1],
                active_lanes[2],
                active_lanes[3],
            ]),
            Lane4::mask_from_bools([
                active_lanes[4],
                active_lanes[5],
                active_lanes[6],
                active_lanes[7],
            ]),
            Lane4::mask_from_bools([
                active_lanes[8],
                active_lanes[9],
                active_lanes[10],
                active_lanes[11],
            ]),
            Lane4::mask_from_bools([
                active_lanes[12],
                active_lanes[13],
                active_lanes[14],
                active_lanes[15],
            ]),
        ]);
        let initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
            Lane16::from_array(core::array::from_fn(|i| {
                let sentinel = match i % 4 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => 1.0e30,
                    _ => -1.0e30,
                };
                let value = ((r * 13 + i) as f32) * 0.25 - 3.0;
                if active_lanes[i] {
                    value
                } else {
                    sentinel
                }
            }))
        });
        (initial, active)
    }

    #[test]
    fn partial_sample_lod_and_texel_fetch_use_batch_samplers_and_keep_inactive_lanes() {
        let (initial, active) = partial_sampler_state();
        let cases = [
            (
                Op::Sample2DLod {
                    dst: 0,
                    sampler: 0,
                    u: 10,
                    v: 11,
                    lod: 12,
                },
                [10u16, 11, 12],
            ),
            (
                Op::Sample2DLod {
                    dst: 10,
                    sampler: 0,
                    u: 10,
                    v: 11,
                    lod: 12,
                },
                [10u16, 11, 12],
            ),
            (
                Op::TexelFetch2D {
                    dst: 0,
                    sampler: 0,
                    x: 10,
                    y: 11,
                    lod: 12,
                },
                [10u16, 11, 12],
            ),
            (
                Op::TexelFetch2D {
                    dst: 10,
                    sampler: 0,
                    x: 10,
                    y: 11,
                    lod: 12,
                },
                [10u16, 11, 12],
            ),
        ];
        for (op, [a, b, c]) in cases {
            let sampler = CountingSampler::new();
            let actual = run_fast_sampler(op, &initial, active, &sampler);
            let dst = match op {
                Op::Sample2DLod { dst, .. } | Op::TexelFetch2D { dst, .. } => usize::from(dst),
                _ => unreachable!(),
            };
            let sum = initial[usize::from(a)]
                .add(initial[usize::from(b)])
                .add(initial[usize::from(c)]);
            for ch in 0..4 {
                let want = Lane16::select(
                    active,
                    sum.add(Lane16::splat_f32(ch as f32)),
                    initial[dst + ch],
                );
                assert_eq!(bits(actual[dst + ch]), bits(want), "{op:?} channel {ch}");
            }
            for r in 0..FAST_REG_CAP {
                if r < dst || r >= dst + 4 {
                    assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
                }
            }
            match op {
                Op::Sample2DLod { .. } => {
                    assert_eq!(sampler.batch_lod.get(), 1, "{op:?}");
                    assert_eq!(sampler.quad_lod.get(), 0, "{op:?}");
                }
                Op::TexelFetch2D { .. } => {
                    assert_eq!(sampler.batch_fetch.get(), 1, "{op:?}");
                    assert_eq!(sampler.quad_fetch.get(), 0, "{op:?}");
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn dead_batch_samples_skip_the_sampler_and_keep_every_register() {
        let (initial, _) = partial_sampler_state();
        let dead = Lane16::zero();
        let cases = [
            Op::Sample2DLod {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            Op::TexelFetch2D {
                dst: 0,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
            Op::Sample2D {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
            },
            Op::Sample2DShadow {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
                ref_z: 12,
            },
        ];
        for op in cases {
            let sampler = CountingSampler::new();
            let actual = run_fast_sampler(op, &initial, dead, &sampler);
            assert_eq!(sampler.batch_2d.get(), 0, "{op:?}");
            assert_eq!(sampler.quad_2d.get(), 0, "{op:?}");
            assert_eq!(sampler.batch_lod.get(), 0, "{op:?}");
            assert_eq!(sampler.quad_lod.get(), 0, "{op:?}");
            assert_eq!(sampler.batch_fetch.get(), 0, "{op:?}");
            assert_eq!(sampler.quad_fetch.get(), 0, "{op:?}");
            assert_eq!(sampler.batch_shadow.get(), 0, "{op:?}");
            for r in 0..FAST_REG_CAP {
                assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
            }
        }
    }

    #[test]
    fn partial_sample_lod_16_matches_scalar_texture_reference_with_nan_inactive_lanes() {
        use crate::texture::{
            BoundSamplers, FilterMode, MipFilterMode, SamplerState, TexDataType, TexFormat,
            Texture, TextureTarget, UnpackParams, WrapMode,
        };
        let mut tex = Texture::new(TextureTarget::Tex2D);
        for (level, size) in [(0usize, 16u32), (1, 8), (2, 4)] {
            let count = (size * size * 4) as usize;
            let data: Vec<u8> = (0..count)
                .map(|i| ((i * 7 + level * 31) & 0xff) as u8)
                .collect();
            tex.upload_2d(
                0,
                level,
                size,
                size,
                TexFormat::Rgba8,
                TexDataType::UnsignedByte,
                Some(&data),
                UnpackParams::default(),
            )
            .expect("upload level");
        }
        let (initial, active) = partial_sampler_state();
        let base = SamplerState {
            min_filter: FilterMode::Linear,
            mip_filter: MipFilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            ..SamplerState::default()
        };
        let states = [
            base,
            SamplerState {
                wrap_s: WrapMode::Repeat,
                wrap_t: WrapMode::Repeat,
                ..base
            },
        ];
        for state in states {
            let samplers = BoundSamplers {
                units: [Some((&tex, state)); crate::shader::ir::MAX_SAMPLERS],
            };
            let op = Op::Sample2DLod {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            };
            let ctx = Ctx {
                uniforms: &[],
                samplers: &samplers,
                builtins: &[],
                inputs: &[],
                const_pool: &[],
                fragment: true,
                deriv_scale: 1.0,
            };
            let mut compiled = Vec::new();
            assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
            let mut actual = initial;
            let mut vert = [Lane16::zero(); 4];
            let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs = Outs {
                vert: Some(&mut vert),
                frag: Some(&mut frag),
            };
            fast_op::run(
                &compiled,
                &[op],
                FastRegs(&mut actual),
                &mut LaneMasks::new(),
                &ctx,
                &mut outs,
                active,
            );
            let mut expected = initial;
            for q in 0..4 {
                if !active.0[q].mask_any() {
                    continue;
                }
                let out =
                    samplers.sample_2d_lod(0, initial[10].0[q], initial[11].0[q], initial[12].0[q]);
                for c in 0..4 {
                    expected[c].0[q] = Lane4::select(active.0[q], out[c], expected[c].0[q]);
                }
            }
            for r in 0..FAST_REG_CAP {
                assert_eq!(bits(actual[r]), bits(expected[r]), "reg {r} {state:?}");
            }
        }
    }

    #[test]
    fn partial_sample_2d_and_shadow_keep_inactive_lanes() {
        let (initial, active) = partial_sampler_state();
        let sum = initial[10].add(initial[11]);
        for op in [
            Op::Sample2D {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
            },
            Op::Sample2D {
                dst: 10,
                sampler: 0,
                u: 10,
                v: 11,
            },
        ] {
            let sampler = CountingSampler::new();
            let actual = run_fast_sampler(op, &initial, active, &sampler);
            let dst = match op {
                Op::Sample2D { dst, .. } => usize::from(dst),
                _ => unreachable!(),
            };
            for ch in 0..4 {
                let value = sum.add(Lane16::splat_f32(ch as f32));
                let want = Lane16::select(active, value, initial[dst + ch]);
                assert_eq!(bits(actual[dst + ch]), bits(want), "{op:?} channel {ch}");
            }
            assert_eq!(sampler.batch_2d.get(), 1, "{op:?}");
            assert_eq!(sampler.quad_2d.get(), 0, "{op:?}");
        }

        let op = Op::Sample2DShadow {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
            ref_z: 12,
        };
        let sampler = CountingSampler::new();
        let actual = run_fast_sampler(op, &initial, active, &sampler);
        let want = Lane16::select(active, sum.add(initial[12]), initial[0]);
        assert_eq!(bits(actual[0]), bits(want), "{op:?}");
        for r in 1..FAST_REG_CAP {
            assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
        }
        assert_eq!(sampler.batch_shadow.get(), 1, "{op:?}");
    }

    #[test]
    fn partial_mask_return_vec4_at_depth_zero_matches_the_wide_stream() {
        // `if (x < 8) { gl_FragColor = a; return; } gl_FragColor = b; return;`: the last return
        // sits at mask depth 0 with `active == alive`, so its direct write must match the wide
        // interpreter for a full batch and for a batch that leaves lanes outside the mask.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Lt { dst: 1, a: 0, b: 2 },
            Op::MaskPush { cond: 1, skip: 6 },
            Op::Mov { dst: 4, src: 3 },
            Op::Mov { dst: 5, src: 3 },
            Op::ReturnVec4 { src: 4 },
            Op::MaskPop,
            Op::Mov { dst: 4, src: 6 },
            Op::Mov { dst: 5, src: 6 },
            Op::ReturnVec4 { src: 4 },
        ];
        let consts = vec![(2, 8.0), (3, 1.0), (6, 2.0)];
        let inputs = vec![lanes(|i| i as f32)];
        let fast = shader(ops.clone(), 8, consts.clone());
        let wide = shader(ops, 300, consts);
        let full = Lane16::all_ones();
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(12.0));
        for active in [full, partial] {
            let (fast_out, fast_mask) = run_fragment(&fast, &inputs, active);
            let (wide_out, wide_mask) = run_fragment(&wide, &inputs, active);
            for slot in 0..MAX_MRT_OUTPUTS {
                for lane in 0..4usize {
                    assert_eq!(bits(fast_out[slot][lane]), bits(wide_out[slot][lane]));
                }
            }
            assert_eq!(bits(fast_mask), bits(wide_mask));
            let got = fast_out[0][0].to_array();
            for (lane, value) in got.iter().enumerate() {
                let want = if lane < 8 {
                    1.0
                } else if lane < 12 || active.mask_all() {
                    2.0
                } else {
                    0.0
                };
                assert_eq!(*value, want, "lane {lane}");
            }
        }
    }

    /// Optimizes `raw`, then runs the packed path (which executes `UniformSpan` on lane 0) against
    /// the wide interpreter, which ignores the marker and runs the same ops 16-wide.
    fn optimized_parity(
        raw: RawShader,
        inputs: &[Lane16],
        active: Lane16,
    ) -> (CompiledShader, [[Lane16; 4]; MAX_MRT_OUTPUTS]) {
        let fast = crate::shader::opt::optimize_and_verify(raw).expect("optimizes");
        let mut wide = fast.clone();
        wide.num_regs = 300;
        let (fast_out, fast_mask) = run_fragment(&fast, inputs, active);
        let (wide_out, wide_mask) = run_fragment(&wide, inputs, active);
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(
                    bits(fast_out[slot][lane]),
                    bits(wide_out[slot][lane]),
                    "slot {slot} lane {lane}"
                );
            }
        }
        assert_eq!(bits(fast_mask), bits(wide_mask), "surviving mask");
        (fast, fast_out)
    }

    fn raw_fragment(ops: Vec<Op>, num_regs: u16, consts: Vec<(u16, f32)>) -> RawShader {
        RawShader {
            stage: ShaderStage::Fragment,
            ops,
            num_regs,
            const_inits: consts,
            uniform_inits: Vec::new(),
            one_reg: 0,
            reflection: ShaderReflection::default(),
        }
    }

    fn span_count(shader: &CompiledShader) -> usize {
        shader
            .ops
            .iter()
            .filter(|op| matches!(op, Op::UniformSpan { .. }))
            .count()
    }

    /// The additive-particle loop's uniform `fi`/`c`/`r`/`col` chains are one big span.
    #[test]
    fn uniform_span_captures_the_particle_loop_and_stays_bit_exact() {
        let src = r#"#version 300 es
precision highp float;
precision highp int;
in vec2 v_uv;
out vec4 fragColor;
float h21(vec2 p){ vec3 p3=fract(vec3(p.xyx)*0.1031); p3+=dot(p3,p3.yzx+33.33); return fract((p3.x+p3.y)*p3.z); }
void main(){
  vec2 uv=v_uv;
  vec3 acc=vec3(0.02,0.02,0.04);
  for(int i=0;i<128;i++){
    float fi=float(i);
    vec2 c=vec2(fract(fi*0.618),fract(fi*0.414));
    float r=0.02+0.05*h21(vec2(fi,3.0));
    float a=smoothstep(r,0.0,length(uv-c));
    vec3 col=0.5+0.5*cos(vec3(0.0,2.0,4.0)+fi*0.3);
    acc+=col*a*0.6;
  }
  fragColor=vec4(acc,1.0);
}
"#;
        let raw = crate::shader::glsl::compile_stage(
            src,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl2,
        )
        .expect("particle shader compiles");
        let inputs = vec![
            lanes(|i| (i as f32) * 0.0625 - 0.5),
            lanes(|i| (i as f32) * 0.03125 + 0.25),
        ];
        let (shader, _) = optimized_parity(raw.clone(), &inputs, Lane16::all_ones());
        let spans: Vec<u16> = shader
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::UniformSpan { len } => Some(*len),
                _ => None,
            })
            .collect();
        assert!(
            !spans.is_empty(),
            "expected a uniform span: {:?}",
            shader.ops
        );
        assert!(
            spans.iter().any(|&len| len >= 15),
            "the loop-counter chain is one big span, got {spans:?}"
        );
        // A partial batch takes the 16-wide fallback and must still match bit for bit.
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(11.0));
        let _ = optimized_parity(raw, &inputs, partial);
    }

    #[test]
    fn uniform_span_batches_loop_uniform_math_and_stays_bit_exact() {
        // `fi * 0.3 + 0.25`, then cos and a square: five uniform ops per iteration. `uv.x - 0.25`
        // stays varying, so only the uniform run may be batched. `fi` is seeded with `Mov` rather
        // than a const init, so the draw-invariant hoister sees it as loop-carried.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoadInput { dst: 1, slot: 1 },
            Op::Mov { dst: 3, src: 9 },
            Op::LoopLt {
                a: 3,
                b: 5,
                exit: 14,
            },
            Op::Mul {
                dst: 10,
                a: 3,
                b: 7,
            },
            Op::Add {
                dst: 11,
                a: 10,
                b: 2,
            },
            Op::Cos { dst: 12, src: 11 },
            Op::Mul {
                dst: 13,
                a: 12,
                b: 12,
            },
            Op::Add {
                dst: 14,
                a: 13,
                b: 12,
            },
            Op::Sub {
                dst: 15,
                a: 0,
                b: 2,
            },
            Op::Mul {
                dst: 16,
                a: 15,
                b: 14,
            },
            Op::MaskedAdd {
                dst: 20,
                a: 20,
                b: 16,
            },
            Op::MaskedAdd { dst: 3, a: 3, b: 4 },
            Op::LoopEnd { target: 3 },
            Op::StoreOutput { slot: 0, src: 20 },
            Op::StoreOutput { slot: 1, src: 12 },
        ];
        let raw = raw_fragment(
            ops,
            32,
            vec![(2, 0.25), (4, 0.125), (5, 8.0), (7, 0.3), (9, 0.0)],
        );
        let inputs = vec![lanes(|i| (i as f32) * 0.0625 - 0.5), lanes(|_| 0.75)];
        let (shader, out) = optimized_parity(raw.clone(), &inputs, Lane16::all_ones());
        // A partial batch must take the 16-wide fallback and still match.
        let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(11.0));
        let _ = optimized_parity(raw, &inputs, partial);
        assert!(
            span_count(&shader) >= 1,
            "expected a uniform span: {:?}",
            shader.ops
        );
        let span = shader
            .ops
            .iter()
            .find_map(|op| match op {
                Op::UniformSpan { len } => Some(*len),
                _ => None,
            })
            .expect("a span");
        assert!(span >= 3, "spans hold at least three ops, got {span}");
        // The varying accumulator really varies, so the scalar splat did not flatten it.
        let got = out[0][0].to_array();
        assert!(
            got.windows(2).any(|w| w[0] != w[1]),
            "accumulator must stay per-lane"
        );
    }

    #[test]
    fn uniform_span_never_covers_a_varying_branch_write() {
        // Negative control: `x` is written under `uv.x > 0.5`, so the three-op run that reads it
        // must not be batched. A wrong "uniform" verdict would show up as a parity mismatch.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::Gt { dst: 1, a: 0, b: 2 },
            Op::LoopLt {
                a: 3,
                b: 5,
                exit: 11,
            },
            Op::MaskPush { cond: 1, skip: 6 },
            Op::Mov { dst: 10, src: 4 },
            Op::MaskPop,
            Op::Add {
                dst: 11,
                a: 10,
                b: 6,
            },
            Op::Mul {
                dst: 12,
                a: 11,
                b: 6,
            },
            Op::Add {
                dst: 13,
                a: 12,
                b: 6,
            },
            Op::MaskedAdd { dst: 3, a: 3, b: 7 },
            Op::LoopEnd { target: 2 },
            Op::StoreOutput { slot: 0, src: 13 },
        ];
        let raw = raw_fragment(
            ops,
            32,
            vec![(2, 0.5), (3, 0.0), (4, 5.0), (5, 8.0), (6, 0.5), (7, 1.0)],
        );
        let inputs = vec![lanes(|i| (i as f32) * 0.125 - 0.5)];
        let (shader, _) = optimized_parity(raw, &inputs, Lane16::all_ones());
        assert_eq!(
            span_count(&shader),
            0,
            "a varying branch write is not uniform: {:?}",
            shader.ops
        );
    }

    #[test]
    fn uniform_span_never_covers_a_loop_carried_varying_value() {
        // Negative control: `acc = acc + uv.x` on iteration 2 makes every later value per-lane,
        // so the fixed point must retract `acc` and leave the three-op run alone.
        let ops = vec![
            Op::LoadInput { dst: 0, slot: 0 },
            Op::LoopLt {
                a: 2,
                b: 3,
                exit: 9,
            },
            Op::Add { dst: 4, a: 4, b: 0 },
            Op::Add { dst: 5, a: 4, b: 6 },
            Op::Mul { dst: 6, a: 5, b: 6 },
            Op::Add { dst: 7, a: 6, b: 6 },
            Op::MaskedAdd { dst: 2, a: 2, b: 8 },
            Op::LoopEnd { target: 1 },
            Op::StoreOutput { slot: 0, src: 7 },
        ];
        let raw = raw_fragment(ops, 32, vec![(2, 0.0), (3, 8.0), (6, 0.5), (8, 1.0)]);
        let inputs = vec![lanes(|i| (i as f32) * 0.25 - 1.0)];
        let (shader, _) = optimized_parity(raw, &inputs, Lane16::all_ones());
        assert_eq!(
            span_count(&shader),
            0,
            "loop-carried varying value: {:?}",
            shader.ops
        );
    }

    #[test]
    fn new_texture_ops_route_to_the_sampler_contract() {
        // The W34 ops take the shared cold sampler path; the `NullSampler` defaults pin what each
        // one writes, which also proves the arms exist and the destination windows match.
        let initial = [Lane16::zero(); FAST_REG_CAP];
        let cases = [
            (
                Op::Sample2DShadow {
                    dst: 3,
                    sampler: 0,
                    u: 0,
                    v: 1,
                    ref_z: 2,
                },
                3u16,
                [1.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::Sample2DArray {
                    dst: 3,
                    sampler: 0,
                    u: 0,
                    v: 1,
                    layer: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::SampleCubeLod {
                    dst: 3,
                    sampler: 0,
                    dir: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 1.0],
            ),
            (
                Op::Sample2DArrayLod {
                    dst: 3,
                    sampler: 0,
                    uvl: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::Sample3D {
                    dst: 3,
                    sampler: 0,
                    u: 0,
                    v: 1,
                    w: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::Sample3DLod {
                    dst: 3,
                    sampler: 0,
                    uvw: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::TexelFetch2DArray {
                    dst: 3,
                    sampler: 0,
                    xyl: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::TexelFetch3D {
                    dst: 3,
                    sampler: 0,
                    xyz: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
            (
                Op::TextureSize3D {
                    dst: 3,
                    sampler: 0,
                    lod: 2,
                },
                3u16,
                [0.0, 0.0, 0.0, 0.0],
            ),
        ];
        for (op, dst, want) in cases {
            let regs = run_program(&[op], &initial, Lane16::all_ones());
            for (k, expected) in want.iter().enumerate() {
                assert_eq!(
                    regs[usize::from(dst) + k].to_array()[0],
                    *expected,
                    "{op:?} channel {k}"
                );
            }
        }
    }

    #[test]
    fn smoothstep_and_reflect3_match_their_unfused_chains() {
        let initial: [Lane16; FAST_REG_CAP] =
            core::array::from_fn(|r| lanes(|i| ((r * 7 + i * 3) % 23) as f32 * 0.25 - 2.0));
        let mut initial = initial;
        for (r, v) in [(10u16, 0.0), (11, 1.0), (12, 2.0), (13, 3.0)] {
            initial[usize::from(r)] = Lane16::splat_f32(v);
        }
        let active = lanes(|i| i as f32).lt(Lane16::splat_f32(13.0));
        // e0 broadcast at 0, e1 at 1..4, x at 4..7; nine unfused ops per lane.
        let mut unfused = Vec::new();
        for k in 0..3u16 {
            unfused.push(Op::Sub {
                dst: 20 + k,
                a: 4 + k,
                b: 0,
            });
            unfused.push(Op::Sub {
                dst: 23 + k,
                a: 1 + k,
                b: 0,
            });
            unfused.push(Op::Div {
                dst: 26 + k,
                a: 20 + k,
                b: 23 + k,
            });
            unfused.push(Op::Max {
                dst: 29 + k,
                a: 26 + k,
                b: 10,
            });
            unfused.push(Op::Min {
                dst: 32 + k,
                a: 29 + k,
                b: 11,
            });
            unfused.push(Op::Mul {
                dst: 35 + k,
                a: 32 + k,
                b: 32 + k,
            });
            unfused.push(Op::Mul {
                dst: 38 + k,
                a: 12,
                b: 32 + k,
            });
            unfused.push(Op::Sub {
                dst: 41 + k,
                a: 13,
                b: 38 + k,
            });
            unfused.push(Op::Mul {
                dst: 50 + k,
                a: 35 + k,
                b: 41 + k,
            });
        }
        let fused = Op::Smoothstep {
            dst: 50,
            x: 4,
            e0: 0,
            e1: 1,
            count: 3,
            flags: 0b001,
        };
        let a = run_program(&unfused, &initial, active);
        let b = run_program(&[fused], &initial, active);
        for k in 0..3u16 {
            assert_eq!(
                bits(a[usize::from(50 + k)]),
                bits(b[usize::from(50 + k)]),
                "lane {k}"
            );
        }
        // reflect(i, n) = i - 2 * dot(n, i) * n, i at 0..3 and n at 3..6.
        let unfused = vec![
            Op::Dot3 {
                dst: 20,
                a: 3,
                b: 0,
            },
            Op::Mul {
                dst: 21,
                a: 12,
                b: 20,
            },
            Op::Mul {
                dst: 22,
                a: 21,
                b: 3,
            },
            Op::Mul {
                dst: 23,
                a: 21,
                b: 4,
            },
            Op::Mul {
                dst: 24,
                a: 21,
                b: 5,
            },
            Op::Sub {
                dst: 60,
                a: 0,
                b: 22,
            },
            Op::Sub {
                dst: 61,
                a: 1,
                b: 23,
            },
            Op::Sub {
                dst: 62,
                a: 2,
                b: 24,
            },
        ];
        let fused = Op::Reflect3 {
            dst: 60,
            i: 0,
            n: 3,
        };
        let a = run_program(&unfused, &initial, active);
        let b = run_program(&[fused], &initial, active);
        for k in 0..3u16 {
            assert_eq!(
                bits(a[usize::from(60 + k)]),
                bits(b[usize::from(60 + k)]),
                "lane {k}"
            );
        }
    }

    #[test]
    fn fused_ops_lower_from_glsl_and_stay_fast_slow_exact() {
        let src = r#"#version 300 es
precision highp float;
in vec3 v_n;
out vec4 fragColor;
void main(){
  vec3 i = normalize(vec3(0.3, -0.7, 0.5));
  vec3 r = reflect(i, normalize(v_n));
  fragColor = vec4(r, smoothstep(0.1, 0.9, r.y));
}
"#;
        let raw = crate::shader::glsl::compile_stage(
            src,
            ShaderStage::Fragment,
            crate::shader::ir::GlApi::WebGl2,
        )
        .expect("shader compiles");
        assert!(
            raw.ops
                .iter()
                .any(|op| matches!(op, Op::Smoothstep { .. } | Op::Reflect3 { .. })),
            "{:?}",
            raw.ops
        );
        let shader = crate::shader::opt::optimize_and_verify(raw).expect("optimizes");
        assert!(
            shader
                .ops
                .iter()
                .any(|op| matches!(op, Op::Smoothstep { .. } | Op::Reflect3 { .. })),
            "fused ops survive optimization: {:?}",
            shader.ops
        );
        let inputs = vec![lanes(|i| (i as f32) * 0.125 - 1.0)];
        let mut wide = shader.clone();
        wide.num_regs = 300;
        let (fast_out, fast_mask) = run_fragment(&shader, &inputs, Lane16::all_ones());
        let (wide_out, wide_mask) = run_fragment(&wide, &inputs, Lane16::all_ones());
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(bits(fast_out[slot][lane]), bits(wide_out[slot][lane]));
            }
        }
        assert_eq!(bits(fast_mask), bits(wide_mask));
    }

    #[test]
    fn vec_mix_and_clamp_match_their_two_op_lowerings() {
        // `VecMixS` is `a + (b - a) * t` and `VecClampS` is `min(max(src, lo), hi)`; both must
        // reproduce the exact two-op sequences, including a `dst` that aliases a source.
        let initial: [Lane16; FAST_REG_CAP] =
            core::array::from_fn(|r| lanes(|i| (r * 13 + i * 7) as f32 * 0.125 - 4.0));
        let active = lanes(|i| i as f32).lt(Lane16::splat_f32(12.0));
        let pairs = [
            (
                vec![
                    Op::VecBin {
                        op: VecBinOp::Sub,
                        count: 4,
                        dst: 40,
                        a: 21,
                        b: 20,
                    },
                    Op::VecFmaddS {
                        count: 4,
                        dst: 30,
                        a: 40,
                        s: 22,
                        c: 20,
                    },
                ],
                Op::VecMixS {
                    dst: 30,
                    a: 20,
                    b: 21,
                    t: 22,
                    count: 4,
                },
                30u16,
            ),
            (
                vec![
                    Op::VecBinS {
                        op: VecBinOp::Max,
                        count: 4,
                        dst: 40,
                        a: 20,
                        s: 22,
                    },
                    Op::VecBinS {
                        op: VecBinOp::Min,
                        count: 4,
                        dst: 30,
                        a: 40,
                        s: 23,
                    },
                ],
                Op::VecClampS {
                    dst: 30,
                    src: 20,
                    lo: 22,
                    hi: 23,
                    count: 4,
                },
                30u16,
            ),
            // Aliasing destination: the fused op must write the same per-component value.
            (
                vec![
                    Op::VecBin {
                        op: VecBinOp::Sub,
                        count: 4,
                        dst: 41,
                        a: 21,
                        b: 20,
                    },
                    Op::VecFmaddS {
                        count: 4,
                        dst: 20,
                        a: 41,
                        s: 22,
                        c: 20,
                    },
                ],
                Op::VecMixS {
                    dst: 20,
                    a: 20,
                    b: 21,
                    t: 22,
                    count: 4,
                },
                20u16,
            ),
        ];
        for (pair, fused, dst) in pairs {
            let pair_regs = run_program(&pair, &initial, active);
            let fused_regs = run_program(std::slice::from_ref(&fused), &initial, active);
            for k in 0..4u16 {
                assert_eq!(
                    bits(pair_regs[usize::from(dst + k)]),
                    bits(fused_regs[usize::from(dst + k)]),
                    "{fused:?} vs {pair:?} channel {k}"
                );
            }
        }
    }

    /// Runs `ops` on the packed interpreter from `initial`, returning the register file.
    fn run_program(
        ops: &[Op],
        initial: &[Lane16; FAST_REG_CAP],
        active: Lane16,
    ) -> [Lane16; FAST_REG_CAP] {
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut regs = *initial;
        let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut outs = Outs {
            vert: None,
            frag: Some(&mut frag),
        };
        let mut compiled = Vec::new();
        assert!(fast_op::compile(ops, &mut compiled), "{ops:?} encodes");
        fast_op::run(
            &compiled,
            ops,
            FastRegs(&mut regs),
            &mut LaneMasks::new(),
            &ctx,
            &mut outs,
            active,
        );
        regs
    }

    #[test]
    fn bit_intrinsics_follow_gles_edges() {
        // findLSB(0) = -1, findMSB(0) = -1, findMSB(-1) = -1, bitCount and bitfieldReverse are
        // over the 32-bit two's-complement pattern, and an out-of-range bitfield is safe.
        let un_cases = [
            (BitUnOp::FindLsb, 0.0, -1.0),
            (BitUnOp::FindLsb, 12.0, 2.0),
            (BitUnOp::FindMsb, 0.0, -1.0),
            (BitUnOp::FindMsb, -1.0, -1.0),
            (BitUnOp::FindMsb, -2.0, 0.0),
            (BitUnOp::FindMsb, 1.0, 0.0),
            (BitUnOp::FindMsb, 1024.0, 10.0),
            // `0xFFFFFFFFu` is the `-1` bit pattern: unsigned form reports 31, signed form -1.
            (BitUnOp::FindMsbU, 0.0, -1.0),
            (BitUnOp::FindMsbU, -1.0, 31.0),
            (BitUnOp::FindMsbU, -2.0, 31.0),
            (BitUnOp::FindMsbU, 1.0, 0.0),
            (BitUnOp::FindMsbU, 1024.0, 10.0),
            (BitUnOp::BitCount, 255.0, 8.0),
            (BitUnOp::BitCount, -1.0, 32.0),
            (BitUnOp::BitfieldReverse, 1.0, i32::MIN as f32),
        ];
        for (op, src, want) in un_cases {
            let (fast, slow) = bit_un_both(op, src);
            assert_eq!(fast.to_array(), [want; 16], "{op:?}({src}) on FastRegs");
            assert_eq!(slow.to_array(), [want; 16], "{op:?}({src}) on SliceRegs");
        }
        let field_cases = [
            (
                Op::BitfieldExtract {
                    dst: 1,
                    val: 0,
                    offset: 4,
                    bits: 8,
                    signed: false,
                },
                0x1234 as f32,
                0x23 as f32,
            ),
            (
                Op::BitfieldExtract {
                    dst: 1,
                    val: 0,
                    offset: 0,
                    bits: 4,
                    signed: true,
                },
                0xF8 as f32,
                -8.0,
            ),
            (
                Op::BitfieldExtract {
                    dst: 1,
                    val: 0,
                    offset: 30,
                    bits: 4,
                    signed: false,
                },
                0xF0 as f32,
                0.0,
            ),
            (
                Op::BitfieldExtract {
                    dst: 1,
                    val: 0,
                    offset: 0,
                    bits: 0,
                    signed: false,
                },
                0xF0 as f32,
                0.0,
            ),
        ];
        for (op, value, want) in field_cases {
            let (fast, slow) = bitfield_both(op, value, 0.0);
            assert_eq!(fast.to_array(), [want; 16], "{op:?} on FastRegs");
            assert_eq!(slow.to_array(), [want; 16], "{op:?} on SliceRegs");
        }
        let insert = Op::BitfieldInsert {
            dst: 1,
            base: 0,
            insert: 6,
            offset: 0,
            bits: 4,
        };
        let (fast, slow) = bitfield_both(insert, 0xF0 as f32, 0x0F as f32);
        assert_eq!(
            fast.to_array(),
            [0xFFu32 as f32; 16],
            "{insert:?} on FastRegs"
        );
        assert_eq!(
            slow.to_array(),
            [0xFFu32 as f32; 16],
            "{insert:?} on SliceRegs"
        );
    }

    fn bit_un_both(op: BitUnOp, src: f32) -> (Lane16, Lane16) {
        bit_op_both(Op::BitUn { dst: 1, op, src: 0 }, src, 0.0)
    }

    /// Runs `bitfieldExtract`/`bitfieldInsert` on both interpreters, with the scalar offset and
    /// bits taken from the template op's literal fields.
    fn bitfield_both(template: Op, value: f32, insert: f32) -> (Lane16, Lane16) {
        let (offset, bits) = match template {
            Op::BitfieldExtract { offset, bits, .. } | Op::BitfieldInsert { offset, bits, .. } => {
                (offset, bits)
            }
            _ => (0, 0),
        };
        let op = match template {
            Op::BitfieldExtract {
                dst, val, signed, ..
            } => Op::BitfieldExtract {
                dst,
                val,
                offset: 4,
                bits: 5,
                signed,
            },
            Op::BitfieldInsert {
                dst, base, insert, ..
            } => Op::BitfieldInsert {
                dst,
                base,
                insert,
                offset: 4,
                bits: 5,
            },
            other => other,
        };
        let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
        fast_regs[0] = Lane16::splat_f32(value);
        fast_regs[4] = Lane16::splat_f32(offset as f32);
        fast_regs[5] = Lane16::splat_f32(bits as f32);
        fast_regs[6] = Lane16::splat_f32(insert);
        let mut slow_regs = fast_regs;
        let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut slow_frag = fast_frag;
        let mut fast_out = Outs {
            vert: None,
            frag: Some(&mut fast_frag),
        };
        let mut slow_out = Outs {
            vert: None,
            frag: Some(&mut slow_frag),
        };
        let ctx = Ctx {
            uniforms: &[],
            samplers: &NullSampler,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut fast_masks = LaneMasks::new();
        let mut slow_masks = LaneMasks::new();
        let active = Lane16::all_ones();
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&[op], &mut compiled), "{op:?} encodes");
        fast_op::run(
            &compiled,
            &[op],
            FastRegs(&mut fast_regs),
            &mut fast_masks,
            &ctx,
            &mut fast_out,
            active,
        );
        run_slow(
            SliceRegs(&mut slow_regs),
            &mut slow_masks,
            &ctx,
            &mut slow_out,
            &[op],
            active,
        );
        (fast_regs[1], slow_regs[1])
    }
}
