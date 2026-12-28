// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deterministic `CompiledShader` -> `wasm32+simd128` module emitter for Gale.
//!
//! `emit_frag_wasm` lowers a fragment `CompiledShader` straight from its bytecode into one
//! self-contained binary module exporting `shade_batch(ctx_ptr: i32) -> i32`. The emitter has no
//! dependencies and is deterministic: the same program always yields identical bytes. Any op
//! outside the covered set (control flow, discard, aux builtins, transcendentals, cube or
//! indexed loads) returns `None`, so callers fall back to the VM.

use crate::shader::gale::{
    build_id, program_digest, EmittedShaderModule, COMPILED_SHADER_ABI_VERSION, CTX_OFF_ACTIVE_PTR,
    CTX_OFF_FRAG_X_PTR, CTX_OFF_FRAG_Y_PTR, CTX_OFF_INPUTS_PTR, CTX_OFF_OUTS_PTR,
    CTX_OFF_SAMPLE_SCRATCH_PTR, CTX_OFF_UNIFORMS_PTR,
};
use crate::shader::ir::{builtin_id, CompiledShader, Op, VecBinOp, VecUnOp};
use crate::shader::CompiledProgram;

// Wasm SIMD128 opcodes, all behind the `0xfd` prefix. `pmin`/`pmax` keep the GLSL NaN order of
// `Lane4::min`/`Lane4::max`, which is what the VM computes.
const V128_LOAD: u32 = 0x00;
const V128_LOAD32_SPLAT: u32 = 0x09;
const V128_STORE: u32 = 0x0b;
const V128_CONST: u32 = 0x0c;
const F32X4_EQ: u32 = 0x41;
const F32X4_NE: u32 = 0x42;
const F32X4_LT: u32 = 0x43;
const F32X4_GT: u32 = 0x44;
const F32X4_LE: u32 = 0x45;
const F32X4_GE: u32 = 0x46;
const V128_AND: u32 = 0x4e;
const V128_BITSELECT: u32 = 0x52;
const F32X4_FLOOR: u32 = 0x68;
const F32X4_ABS: u32 = 0xe0;
const F32X4_NEG: u32 = 0xe1;
const F32X4_SQRT: u32 = 0xe3;
const F32X4_ADD: u32 = 0xe4;
const F32X4_SUB: u32 = 0xe5;
const F32X4_MUL: u32 = 0xe6;
const F32X4_DIV: u32 = 0xe7;
const F32X4_PMIN: u32 = 0xea;
const F32X4_PMAX: u32 = 0xeb;

// `shade_batch` local indices: param 0 is `ctx_ptr`, then seven i32 pointers, then v128.
const LOC_CTX: u32 = 0;
const LOC_INPUTS: u32 = 1;
const LOC_UNIFORMS: u32 = 2;
const LOC_OUTS: u32 = 3;
const LOC_SCRATCH: u32 = 4;
const LOC_ACTIVE: u32 = 5;
const LOC_FRAG_X: u32 = 6;
const LOC_FRAG_Y: u32 = 7;
const LOC_REG0: u32 = 8;
const MAX_REGS: usize = 48;

const I32_TYPE: u8 = 0x7f;
const V128_TYPE: u8 = 0x7b;
const LOCAL_GET: u8 = 0x20;
const LOCAL_SET: u8 = 0x21;
const I32_LOAD: u8 = 0x28;
const I32_CONST: u8 = 0x41;
const I32_ADD: u8 = 0x6a;
const CALL: u8 = 0x10;
const END: u8 = 0x0b;
const SIMD: u8 = 0xfd;

/// Emits the `shade_batch` module for `program`, or `None` when its fragment bytecode uses an op
/// the emitter does not cover.
#[optimize(size)]
pub fn emit_frag_wasm(program: &CompiledProgram) -> Option<EmittedShaderModule> {
    let fs = &program.fs;
    let refl = &fs.reflection;
    let covered = fs.setup_ops.is_empty()
        && !fs.ops.is_empty()
        && (1..=MAX_REGS).contains(&fs.num_regs)
        && !refl.uses_discard
        && !refl.writes_frag_depth
        && refl.color_output_count <= 1;
    if !covered {
        return None;
    }
    let inputs = program.total_varying_slots;
    let uniforms = program.fs_uniform_f32s;
    let mut emit = Emit::new(fs, inputs, uniforms);
    emit.prologue()?;
    for op in &fs.ops {
        emit.op(op)?;
    }
    i32_const(&mut emit.out, 1);
    emit.out.push(END);
    let uses_sample2d = fs.ops.iter().any(|op| matches!(op, Op::Sample2D { .. }));
    Some(EmittedShaderModule {
        abi_version: COMPILED_SHADER_ABI_VERSION,
        build_id: build_id(),
        program_digest: program_digest(program),
        inputs: inputs.min(u16::from(u8::MAX)) as u8,
        uniforms: uniforms.min(u16::from(u8::MAX)) as u8,
        has_discard: false,
        uses_aux: false,
        wasm_bytes: assemble(uses_sample2d, &emit.out),
    })
}

#[optimize(size)]
fn assemble(uses_sample2d: bool, body: &[u8]) -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let mut types = vec![if uses_sample2d { 2 } else { 1 }];
    types.extend_from_slice(&[0x60, 0x01, I32_TYPE, 0x01, I32_TYPE]);
    let mut imports = vec![if uses_sample2d { 2 } else { 1 }];
    push_name(&mut imports, "env");
    push_name(&mut imports, "memory");
    imports.extend_from_slice(&[0x02, 0x00, 0x01]);
    if uses_sample2d {
        types.extend_from_slice(&[
            0x60, 0x05, I32_TYPE, I32_TYPE, I32_TYPE, I32_TYPE, I32_TYPE, 0,
        ]);
        push_name(&mut imports, "env");
        push_name(&mut imports, "webgl_gale_sample_2d_16");
        imports.extend_from_slice(&[0x00, 0x01]);
    }
    section(&mut m, 1, &types);
    section(&mut m, 2, &imports);
    section(&mut m, 3, &[0x01, 0x00]);
    let mut exports = vec![1];
    push_name(&mut exports, "shade_batch");
    exports.push(0x00);
    leb_u32(&mut exports, if uses_sample2d { 1 } else { 0 });
    section(&mut m, 7, &exports);
    let mut code = vec![1];
    leb_u32(&mut code, body.len() as u32);
    code.extend_from_slice(body);
    section(&mut m, 10, &code);
    m
}
fn section(m: &mut Vec<u8>, id: u8, payload: &[u8]) {
    m.push(id);
    leb_u32(m, payload.len() as u32);
    m.extend_from_slice(payload);
}
fn push_name(out: &mut Vec<u8>, name: &str) {
    leb_u32(out, name.len() as u32);
    out.extend_from_slice(name.as_bytes());
}
fn leb_u32(out: &mut Vec<u8>, mut value: u32) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}
fn i32_const(out: &mut Vec<u8>, value: u32) {
    out.push(I32_CONST);
    if value < 64 {
        out.push(value as u8);
        return;
    }
    out.push((value as u8 & 0x7f) | 0x80);
    out.push((value >> 7) as u8);
}
fn local_get(out: &mut Vec<u8>, index: u32) {
    out.push(LOCAL_GET);
    leb_u32(out, index);
}
fn local_set(out: &mut Vec<u8>, index: u32) {
    out.push(LOCAL_SET);
    leb_u32(out, index);
}
fn memarg(out: &mut Vec<u8>, align: u32, offset: u32) {
    leb_u32(out, align);
    leb_u32(out, offset);
}
fn simd(out: &mut Vec<u8>, opcode: u32) {
    out.push(SIMD);
    leb_u32(out, opcode);
}
fn load_v128(out: &mut Vec<u8>, ptr_local: u32, offset: u32) {
    local_get(out, ptr_local);
    simd(out, V128_LOAD);
    memarg(out, 4, offset);
}
fn load32_splat(out: &mut Vec<u8>, ptr_local: u32, offset: u32) {
    local_get(out, ptr_local);
    simd(out, V128_LOAD32_SPLAT);
    memarg(out, 2, offset);
}
fn const_v128(out: &mut Vec<u8>, value: f32) {
    simd(out, V128_CONST);
    for _ in 0..4 {
        out.extend_from_slice(&value.to_bits().to_le_bytes());
    }
}

struct Emit<'a> {
    fs: &'a CompiledShader,
    out: Vec<u8>,
    inputs: u16,
    uniforms: u16,
}

impl<'a> Emit<'a> {
    fn new(fs: &'a CompiledShader, inputs: u16, uniforms: u16) -> Self {
        let mut out = Vec::new();
        leb_u32(&mut out, 2);
        leb_u32(&mut out, LOC_REG0 - 1);
        out.push(I32_TYPE);
        leb_u32(&mut out, (fs.num_regs * 4 + 1) as u32);
        out.push(V128_TYPE);
        let pointers = [
            (CTX_OFF_INPUTS_PTR, LOC_INPUTS),
            (CTX_OFF_UNIFORMS_PTR, LOC_UNIFORMS),
            (CTX_OFF_OUTS_PTR, LOC_OUTS),
            (CTX_OFF_SAMPLE_SCRATCH_PTR, LOC_SCRATCH),
            (CTX_OFF_ACTIVE_PTR, LOC_ACTIVE),
            (CTX_OFF_FRAG_X_PTR, LOC_FRAG_X),
            (CTX_OFF_FRAG_Y_PTR, LOC_FRAG_Y),
        ];
        for (offset, local) in pointers {
            local_get(&mut out, LOC_CTX);
            out.push(I32_LOAD);
            memarg(&mut out, 2, offset);
            local_set(&mut out, local);
        }
        Self {
            fs,
            out,
            inputs,
            uniforms,
        }
    }

    fn prologue(&mut self) -> Option<()> {
        let fs = self.fs;
        for &(r, value) in &fs.const_inits {
            self.splat(r, value)?;
        }
        for &(r, idx) in &fs.uniform_inits {
            if u32::from(idx) >= u32::from(self.uniforms) {
                return None;
            }
            for q in 0..4 {
                load32_splat(&mut self.out, LOC_UNIFORMS, u32::from(idx) * 4);
                self.pop(r, q)?;
            }
        }
        Some(())
    }

    fn reg(&self, r: u16) -> Option<u32> {
        if usize::from(r) >= self.fs.num_regs {
            return None;
        }
        Some(LOC_REG0 + u32::from(r) * 4)
    }

    fn window(&self, r: u16, count: u8) -> Option<()> {
        if usize::from(r).checked_add(usize::from(count))? > self.fs.num_regs {
            return None;
        }
        Some(())
    }

    fn scratch(&self) -> u32 {
        LOC_REG0 + (self.fs.num_regs * 4) as u32
    }

    fn push(&mut self, r: u16, q: usize) -> Option<()> {
        let local = self.reg(r)? + q as u32;
        local_get(&mut self.out, local);
        Some(())
    }

    fn pop(&mut self, r: u16, q: usize) -> Option<()> {
        let local = self.reg(r)? + q as u32;
        local_set(&mut self.out, local);
        Some(())
    }

    fn per_quad(&mut self, mut body: impl FnMut(&mut Self, usize) -> Option<()>) -> Option<()> {
        for q in 0..4 {
            body(self, q)?;
        }
        Some(())
    }

    fn splat(&mut self, dst: u16, value: f32) -> Option<()> {
        self.per_quad(|e, q| {
            const_v128(&mut e.out, value);
            e.pop(dst, q)
        })
    }

    fn unary(&mut self, dst: u16, src: u16, f: u32) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(src, q)?;
            simd(&mut e.out, f);
            e.pop(dst, q)
        })
    }

    fn binary(&mut self, dst: u16, a: u16, b: u16, f: u32) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(a, q)?;
            e.push(b, q)?;
            simd(&mut e.out, f);
            e.pop(dst, q)
        })
    }

    /// `dst = a * b + c`, the unfused `Lane4::mul_add` of a `+simd128` build.
    fn fmadd(&mut self, dst: u16, a: u16, b: u16, c: u16) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(a, q)?;
            e.push(b, q)?;
            simd(&mut e.out, F32X4_MUL);
            e.push(c, q)?;
            simd(&mut e.out, F32X4_ADD);
            e.pop(dst, q)
        })
    }

    /// GLSL `fract`: `pmin(x - floor(x), 0x3F7FFFFF)`, keeping a NaN in `x`.
    fn fract(&mut self, dst: u16, src: u16) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(src, q)?;
            e.push(src, q)?;
            simd(&mut e.out, F32X4_FLOOR);
            simd(&mut e.out, F32X4_SUB);
            const_v128(&mut e.out, f32::from_bits(0x3F7F_FFFF));
            simd(&mut e.out, F32X4_PMIN);
            e.pop(dst, q)
        })
    }

    fn clamp(&mut self, dst: u16, x: u16, lo: u16, hi: u16) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(x, q)?;
            e.push(lo, q)?;
            simd(&mut e.out, F32X4_PMAX);
            e.push(hi, q)?;
            simd(&mut e.out, F32X4_PMIN);
            e.pop(dst, q)
        })
    }

    fn step(&mut self, dst: u16, edge: u16, x: u16) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(x, q)?;
            e.push(edge, q)?;
            simd(&mut e.out, F32X4_GE);
            const_v128(&mut e.out, 1.0);
            simd(&mut e.out, V128_AND);
            e.pop(dst, q)
        })
    }

    /// `dst = cond != 0 ? t : f`, matching `Lane16::select(mask_from_nonzero(cond), t, f)`.
    fn select(&mut self, dst: u16, cond: u16, t: u16, f: u16) -> Option<()> {
        self.per_quad(|e, q| {
            e.push(t, q)?;
            e.push(f, q)?;
            e.push(cond, q)?;
            const_v128(&mut e.out, 0.0);
            simd(&mut e.out, F32X4_NE);
            simd(&mut e.out, V128_BITSELECT);
            e.pop(dst, q)
        })
    }

    /// Leaves `(a0*b0 + a1*b1) + a2*b2` on the stack for quad `q`.
    fn dot(&mut self, a: u16, b: u16, q: usize) -> Option<()> {
        for i in 0..3u16 {
            self.push(a + i, q)?;
            self.push(b + i, q)?;
            simd(&mut self.out, F32X4_MUL);
            if i != 0 {
                simd(&mut self.out, F32X4_ADD);
            }
        }
        Some(())
    }

    /// `src * (1 / sqrt(max(dot(src, src), 1e-8)))` over three lanes.
    fn norm3(&mut self, dst: u16, src: u16) -> Option<()> {
        self.window(dst, 3)?;
        self.window(src, 3)?;
        if dst != src && dst < src + 3 && src < dst + 3 {
            return None;
        }
        let scratch = self.scratch();
        for q in 0..4 {
            const_v128(&mut self.out, 1.0);
            self.dot(src, src, q)?;
            const_v128(&mut self.out, 1e-8);
            simd(&mut self.out, F32X4_PMAX);
            simd(&mut self.out, F32X4_SQRT);
            simd(&mut self.out, F32X4_DIV);
            local_set(&mut self.out, scratch);
            for i in 0..3u16 {
                self.push(src + i, q)?;
                local_get(&mut self.out, scratch);
                simd(&mut self.out, F32X4_MUL);
                self.pop(dst + i, q)?;
            }
        }
        Some(())
    }

    /// `dst = a op b` for one elementwise vector op, matching `bin_apply4`.
    fn vec_bin(&mut self, op: VecBinOp, dst: u16, a: u16, b: u16) -> Option<()> {
        let (lhs, rhs, f) = match op {
            VecBinOp::Step => return self.step(dst, a, b),
            VecBinOp::StepR => return self.step(dst, b, a),
            VecBinOp::SubR => (b, a, F32X4_SUB),
            VecBinOp::DivR => (b, a, F32X4_DIV),
            VecBinOp::Add => (a, b, F32X4_ADD),
            VecBinOp::Sub => (a, b, F32X4_SUB),
            VecBinOp::Mul => (a, b, F32X4_MUL),
            VecBinOp::Div => (a, b, F32X4_DIV),
            VecBinOp::Min => (a, b, F32X4_PMIN),
            VecBinOp::Max => (a, b, F32X4_PMAX),
        };
        self.binary(dst, lhs, rhs, f)
    }

    fn vec_un(&mut self, op: VecUnOp, dst: u16, src: u16) -> Option<()> {
        match op {
            VecUnOp::Neg => self.unary(dst, src, F32X4_NEG),
            VecUnOp::Abs => self.unary(dst, src, F32X4_ABS),
            VecUnOp::Sqrt => self.unary(dst, src, F32X4_SQRT),
            VecUnOp::Floor => self.unary(dst, src, F32X4_FLOOR),
            VecUnOp::Fract => self.fract(dst, src),
            _ => None,
        }
    }

    fn load_input(&mut self, dst: u16, slot: u16, count: u8) -> Option<()> {
        self.window(dst, count)?;
        if slot.checked_add(u16::from(count))? > self.inputs {
            return None;
        }
        for k in 0..u16::from(count) {
            let base = u32::from(slot + k) * 64;
            for q in 0..4 {
                load_v128(&mut self.out, LOC_INPUTS, base + (q * 16) as u32);
                self.pop(dst + k, q)?;
            }
        }
        Some(())
    }

    /// Stores `count` registers into fragment color slots, masked by the active lanes.
    fn store_output(&mut self, slot: u16, src: u16, count: u8) -> Option<()> {
        self.window(src, count)?;
        if slot.checked_add(u16::from(count))? > 4 {
            return None;
        }
        for k in 0..u16::from(count) {
            for q in 0..4 {
                let offset = u32::from(slot + k) * 64 + (q * 16) as u32;
                local_get(&mut self.out, LOC_OUTS);
                self.push(src + k, q)?;
                load_v128(&mut self.out, LOC_OUTS, offset);
                load_v128(&mut self.out, LOC_ACTIVE, (q * 16) as u32);
                simd(&mut self.out, V128_BITSELECT);
                simd(&mut self.out, V128_STORE);
                memarg(&mut self.out, 4, offset);
            }
        }
        Some(())
    }

    fn sample2d(&mut self, dst: u16, sampler: u8, u: u16, v: u16) -> Option<()> {
        self.window(dst, 4)?;
        self.reg(u)?;
        self.reg(v)?;
        for (src, base) in [(u, 0u32), (v, 64u32)] {
            for q in 0..4 {
                local_get(&mut self.out, LOC_SCRATCH);
                self.push(src, q)?;
                simd(&mut self.out, V128_STORE);
                memarg(&mut self.out, 4, base + (q * 16) as u32);
            }
        }
        local_get(&mut self.out, LOC_CTX);
        i32_const(&mut self.out, u32::from(sampler));
        for offset in [0u32, 64, 128] {
            local_get(&mut self.out, LOC_SCRATCH);
            i32_const(&mut self.out, offset);
            self.out.push(I32_ADD);
        }
        self.out.push(CALL);
        leb_u32(&mut self.out, 0);
        for ch in 0..4u16 {
            for q in 0..4 {
                let offset = 128 + u32::from(ch) * 64 + (q * 16) as u32;
                load_v128(&mut self.out, LOC_SCRATCH, offset);
                self.pop(dst + ch, q)?;
            }
        }
        Some(())
    }

    fn op(&mut self, op: &Op) -> Option<()> {
        match *op {
            Op::LoadConst { dst, idx } => {
                let bits = self.fs.const_pool.get(usize::from(idx)).copied();
                self.splat(dst, f32::from_bits(bits.unwrap_or(0)))
            }
            Op::LoadInput { dst, slot } => self.load_input(dst, slot, 1),
            Op::VecLoadInput { dst, slot, count } => self.load_input(dst, slot, count),
            Op::StoreOutput { slot, src } => self.store_output(slot, src, 1),
            Op::VecStoreOutput { slot, src, count } => self.store_output(slot, src, count),
            // The fragment entry retires after writing its primary color output.
            Op::ReturnVec4 { src } => self.store_output(0, src, 4),
            Op::LoadBuiltin { dst, id } => {
                let ptr = match id {
                    builtin_id::FRAG_COORD_X => LOC_FRAG_X,
                    builtin_id::FRAG_COORD_Y => LOC_FRAG_Y,
                    _ => return None,
                };
                self.per_quad(|e, q| {
                    load_v128(&mut e.out, ptr, (q * 16) as u32);
                    e.pop(dst, q)
                })
            }
            Op::Mov { dst, src } => self.per_quad(|e, q| {
                e.push(src, q)?;
                e.pop(dst, q)
            }),
            Op::Add { dst, a, b } => self.binary(dst, a, b, F32X4_ADD),
            Op::Sub { dst, a, b } => self.binary(dst, a, b, F32X4_SUB),
            Op::Mul { dst, a, b } => self.binary(dst, a, b, F32X4_MUL),
            Op::Div { dst, a, b } => self.binary(dst, a, b, F32X4_DIV),
            Op::MulAdd { dst, a, b, c } => self.fmadd(dst, a, b, c),
            Op::Neg { dst, src } => self.unary(dst, src, F32X4_NEG),
            Op::Abs { dst, src } => self.unary(dst, src, F32X4_ABS),
            Op::Sqrt { dst, src } => self.unary(dst, src, F32X4_SQRT),
            Op::Floor { dst, src } => self.unary(dst, src, F32X4_FLOOR),
            Op::Fract { dst, src } => self.fract(dst, src),
            Op::Min { dst, a, b } => self.binary(dst, a, b, F32X4_PMIN),
            Op::Max { dst, a, b } => self.binary(dst, a, b, F32X4_PMAX),
            Op::Clamp { dst, x, lo, hi } => self.clamp(dst, x, lo, hi),
            Op::Lt { dst, a, b } => self.binary(dst, a, b, F32X4_LT),
            Op::Le { dst, a, b } => self.binary(dst, a, b, F32X4_LE),
            Op::Gt { dst, a, b } => self.binary(dst, a, b, F32X4_GT),
            Op::Ge { dst, a, b } => self.binary(dst, a, b, F32X4_GE),
            Op::Eq { dst, a, b } => self.binary(dst, a, b, F32X4_EQ),
            Op::Ne { dst, a, b } => self.binary(dst, a, b, F32X4_NE),
            Op::Step { dst, edge, x } => self.step(dst, edge, x),
            Op::Select { dst, cond, t, f } => self.select(dst, cond, t, f),
            Op::Dot3 { dst, a, b } => self.per_quad(|e, q| {
                e.dot(a, b, q)?;
                e.pop(dst, q)
            }),
            Op::Norm3 { dst, src } => self.norm3(dst, src),
            Op::VecBin {
                op,
                count,
                dst,
                a,
                b,
            } => {
                self.window(dst, count)?;
                self.window(a, count)?;
                self.window(b, count)?;
                for k in 0..u16::from(count) {
                    self.vec_bin(op, dst + k, a + k, b + k)?;
                }
                Some(())
            }
            Op::VecBinS {
                op,
                count,
                dst,
                a,
                s,
            } => {
                self.window(dst, count)?;
                self.window(a, count)?;
                self.reg(s)?;
                for k in 0..u16::from(count) {
                    self.vec_bin(op, dst + k, a + k, s)?;
                }
                Some(())
            }
            Op::VecUn {
                op,
                count,
                dst,
                src,
            } => {
                self.window(dst, count)?;
                self.window(src, count)?;
                for k in 0..u16::from(count) {
                    self.vec_un(op, dst + k, src + k)?;
                }
                Some(())
            }
            Op::Sample2D { dst, sampler, u, v } => self.sample2d(dst, sampler, u, v),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;

    const VS_VARY: &str = "precision highp float;\nattribute vec2 a_pos;\nattribute vec4 a_color;\n
varying vec4 v_color;\nvoid main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }\n";

    const VS_UV: &str = "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_uv;\n
varying vec2 v_uv;\nvoid main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }\n";

    const FS_TINT: &str = "precision highp float;\nvarying vec4 v_color;\nuniform vec4 u_tint;\n
void main() { gl_FragColor = v_color * u_tint; }\n";

    const FS_SAMPLE: &str = "precision highp float;\nuniform sampler2D u_tex;\nvarying vec2 v_uv;\n
void main() {\n  vec4 t = texture2D(u_tex, v_uv);\n  vec4 a = t * 0.5;\n
  gl_FragColor = vec4(a.rgb, t.a);\n}\n";

    const FS_DISCARD: &str = "precision highp float;\nvarying vec4 v_color;\n
void main() { if (v_color.a < 0.5) discard; gl_FragColor = v_color; }\n";

    const FS_POW: &str = "precision highp float;\nvarying vec4 v_color;\n
void main() { gl_FragColor = vec4(pow(v_color.rgb, vec3(2.2)), 1.0); }\n";

    fn compile(vs: &str, fs: &str) -> CompiledProgram {
        compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    fn contains(bytes: &[u8], needle: &[u8]) -> bool {
        bytes.windows(needle.len()).any(|window| window == needle)
    }

    #[test]
    fn emits_valid_deterministic_wasm_for_arithmetic_shader() {
        let prog = compile(VS_VARY, FS_TINT);
        let emitted = emit_frag_wasm(&prog).expect("arithmetic tape emits wasm");
        assert_eq!(&emitted.wasm_bytes[..4], b"\0asm");
        assert_eq!(&emitted.wasm_bytes[4..8], &[1, 0, 0, 0]);
        assert_eq!(emitted.abi_version, COMPILED_SHADER_ABI_VERSION);
        assert_eq!(emitted.build_id, build_id());
        assert_eq!(emitted.program_digest, program_digest(&prog));
        assert!(!emitted.has_discard);
        assert!(!emitted.uses_aux);
        assert!(emitted.inputs >= 1);
        assert!(emitted.uniforms >= 1);
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
        assert!(!contains(&emitted.wasm_bytes, b"webgl_gale_sample_2d_16"));
        let again = emit_frag_wasm(&prog).expect("second emit succeeds");
        assert_eq!(again.wasm_bytes, emitted.wasm_bytes);
        assert_eq!(again.program_digest, emitted.program_digest);
    }

    #[test]
    fn emits_wasm_with_sample_import_for_textured_shader() {
        let prog = compile(VS_UV, FS_SAMPLE);
        let emitted = emit_frag_wasm(&prog).expect("textured tape emits wasm");
        assert!(contains(&emitted.wasm_bytes, b"webgl_gale_sample_2d_16"));
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
    }

    #[test]
    fn returns_none_for_discard_or_unsupported_shader() {
        assert!(emit_frag_wasm(&compile(VS_VARY, FS_DISCARD)).is_none());
        let power = compile(VS_VARY, FS_POW);
        assert!(
            emit_frag_wasm(&power).is_none(),
            "K_POW must fall back to the VM"
        );
    }
}
