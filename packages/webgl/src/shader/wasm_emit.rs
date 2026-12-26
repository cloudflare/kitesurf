// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deterministic `MicroTape` -> `wasm32+simd128` module emitter for Gale.
//!
//! `emit_frag_wasm` lowers a recognized fragment tape into one self-contained binary module
//! exporting `shade_batch(ctx_ptr: i32) -> i32`. The emitter has no dependencies and is
//! deterministic: the same tape always yields identical bytes. Any op outside the v1 set
//! (discard, aux builtins, UV deltas, fused chains, transcendentals, weighted samples)
//! returns `None`, so callers fall back to `eval_tape_ops`.

use crate::raster::fast_kernels::{
    recognize, MicroOp, MicroTape, EXT_ABS, EXT_FLOOR, EXT_FRACT, EXT_VABS, EXT_VADDS, EXT_VDIVS,
    EXT_VFLOOR, EXT_VFRACT, EXT_VMAXS, EXT_VMINS, EXT_VNEG, EXT_VSQRT, EXT_VSUBR, EXT_VSUBS, K_ADD,
    K_CLAMP, K_DIV, K_DOT3, K_DOT3_MAX, K_LOAD, K_MAX, K_MIN, K_MOV, K_MUL, K_MULADD, K_NEG,
    K_NORM3, K_NORM3_BIN, K_RSQRT, K_SAMPLE2D, K_SQRT, K_SUB, K_VADD, K_VFMADD, K_VFMADDS, K_VMUL,
    K_VMULS, K_VSUB, MAX_TAPE_CONSTS, MAX_TEMPS, SRC_INPUT, SRC_UNIFORM,
};
use crate::shader::gale::{build_id, program_digest, EmittedShaderModule, COMPILED_SHADER_ABI_VERSION};
use crate::shader::CompiledProgram;

// Wasm SIMD128 opcodes, all behind the `0xfd` prefix. `pmin`/`pmax` keep the GLSL NaN order
// of `Lane4::min`/`Lane4::max`, which is what `eval_tape_ops` computes.
const V128_LOAD: u32 = 0x00;
const V128_LOAD32_SPLAT: u32 = 0x09;
const V128_STORE: u32 = 0x0b;
const V128_CONST: u32 = 0x0c;
const V128_XOR: u32 = 0x51;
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

// `shade_batch` local indices: param 0 is `ctx_ptr`, then four i32 pointers, then v128.
const LOC_CTX: u32 = 0;
const LOC_INPUTS: u32 = 1;
const LOC_UNIFORMS: u32 = 2;
const LOC_OUTS: u32 = 3;
const LOC_SCRATCH: u32 = 4;
/// First v128 local; temp `t` quad `q` lives at `5 + t * 4 + q`.
const LOC_TEMP0: u32 = 5;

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

/// Emits the `shade_batch` module for `program`, or `None` when the tape uses an op the
/// v1 emitter does not cover.
pub fn emit_frag_wasm(program: &CompiledProgram) -> Option<EmittedShaderModule> {
    let kernel = recognize(program, true)?;
    let tape = kernel.micro_tape()?;
    if tape.has_discard() || tape.uses_aux() || tape.uv_delta_count() != 0 {
        return None;
    }
    let ops = tape.ops();
    let uses_sample2d = ops.iter().any(|op| op.kind() & 0x1f == K_SAMPLE2D);
    let body = emit_body(tape)?;
    Some(EmittedShaderModule {
        abi_version: COMPILED_SHADER_ABI_VERSION,
        build_id: build_id(),
        program_digest: program_digest(program),
        inputs: tape.inputs(),
        uniforms: tape.uniforms(),
        has_discard: false,
        uses_aux: false,
        wasm_bytes: assemble(uses_sample2d, &body),
    })
}

/// Lays out the header and the type, import, function, export and code sections.
fn assemble(uses_sample2d: bool, body: &[u8]) -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let mut types = Vec::new();
    leb_u32(&mut types, if uses_sample2d { 2 } else { 1 });
    types.extend_from_slice(&[0x60, 0x01, I32_TYPE, 0x01, I32_TYPE]);
    if uses_sample2d {
        let params = [
            0x60, 0x05, I32_TYPE, I32_TYPE, I32_TYPE, I32_TYPE, I32_TYPE, 0,
        ];
        types.extend_from_slice(&params);
    }
    section(&mut m, 1, &types);
    let mut imports = Vec::new();
    leb_u32(&mut imports, if uses_sample2d { 2 } else { 1 });
    push_name(&mut imports, "env");
    push_name(&mut imports, "memory");
    imports.extend_from_slice(&[0x02, 0x00, 0x01]);
    if uses_sample2d {
        push_name(&mut imports, "env");
        push_name(&mut imports, "webgl_gale_sample_2d_16");
        imports.extend_from_slice(&[0x00, 0x01]);
    }
    section(&mut m, 2, &imports);
    section(&mut m, 3, &[0x01, 0x00]);
    let mut exports = Vec::new();
    leb_u32(&mut exports, 1);
    push_name(&mut exports, "shade_batch");
    exports.push(0x00);
    leb_u32(&mut exports, if uses_sample2d { 1 } else { 0 });
    section(&mut m, 7, &exports);
    let mut code = Vec::new();
    leb_u32(&mut code, 1);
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

/// `i32.const` for the non-negative byte values this emitter uses (`0..=255`).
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

fn temp_local(temp: usize, quad: usize) -> u32 {
    LOC_TEMP0 + (temp * 4 + quad) as u32
}

/// Builds the code body: local groups, prologue, one block per tape op, epilogue.
fn emit_body(tape: &MicroTape) -> Option<Vec<u8>> {
    let ntemps = usize::from(tape.num_temps());
    let mut out = Vec::new();
    leb_u32(&mut out, 2);
    leb_u32(&mut out, 4);
    out.push(I32_TYPE);
    leb_u32(&mut out, (ntemps * 4 + 2) as u32);
    out.push(V128_TYPE);
    let pointers = [
        (0u32, LOC_INPUTS),
        (4, LOC_UNIFORMS),
        (8, LOC_OUTS),
        (20, LOC_SCRATCH),
    ];
    for (offset, local) in pointers {
        local_get(&mut out, LOC_CTX);
        out.push(I32_LOAD);
        memarg(&mut out, 2, offset);
        local_set(&mut out, local);
    }
    let mut emit = Emit { tape, out, ntemps };
    for op in tape.ops() {
        emit.op(op)?;
    }
    for ch in 0..4 {
        for quad in 0..4 {
            local_get(&mut emit.out, LOC_OUTS);
            emit.operand(tape.out()[ch], 0, quad)?;
            simd(&mut emit.out, V128_STORE);
            memarg(&mut emit.out, 4, (ch * 64 + quad * 16) as u32);
        }
    }
    i32_const(&mut emit.out, 1);
    emit.out.push(END);
    Some(emit.out)
}

/// Where `Emit::inv_length` reads its three components from.
#[derive(Clone, Copy)]
enum InvSource {
    /// A three-lane operand run.
    Run(u8),
    /// Three temporaries already written at `dst`.
    Temps(usize),
}

/// Emitter state: the tape, its code body, and the temporary count for bounds checks.
struct Emit<'a> {
    tape: &'a MicroTape,
    out: Vec<u8>,
    ntemps: usize,
}

impl Emit<'_> {
    /// Pushes the v128 for `op` at run offset `off` and quad `quad`, matching `lane_src`.
    fn operand(&mut self, op: u8, off: usize, quad: usize) -> Option<()> {
        if op < 64 {
            let temp = (usize::from(op) + off) & (MAX_TEMPS - 1);
            if temp >= self.ntemps {
                return None;
            }
            local_get(&mut self.out, temp_local(temp, quad));
            return Some(());
        }
        let index = (usize::from(op) & 63) + off;
        match op >> 6 {
            SRC_INPUT => load_v128(&mut self.out, LOC_INPUTS, (index * 64 + quad * 16) as u32),
            SRC_UNIFORM => load32_splat(&mut self.out, LOC_UNIFORMS, (index * 4) as u32),
            _ => {
                let slot = (usize::from(op) + off) & (MAX_TAPE_CONSTS - 1);
                const_v128(&mut self.out, self.tape.consts()[slot]);
            }
        }
        Some(())
    }

    /// Pushes one component of a 3-lane run, matching `resolve_run3`.
    fn run3(&mut self, src: u8, lane: usize, quad: usize) -> Option<()> {
        let base = usize::from(src & 63);
        let len = match src >> 6 {
            0 => self.ntemps,
            SRC_INPUT => usize::from(self.tape.inputs()),
            SRC_UNIFORM => usize::from(self.tape.uniforms()),
            _ => MAX_TAPE_CONSTS,
        };
        if base + 3 > len {
            return None;
        }
        self.operand(src, lane, quad)
    }

    /// Pops the value on the stack into temp `temp` quad `quad`.
    fn store(&mut self, temp: usize, quad: usize) -> Option<()> {
        if temp >= self.ntemps {
            return None;
        }
        local_set(&mut self.out, temp_local(temp, quad));
        Some(())
    }

    /// Scratch v128 local holding a normalizer's reciprocal length.
    fn scratch(&self) -> u32 {
        temp_local(self.ntemps, 1)
    }

    /// Runs `body(k, quad)` for every lane of `width` and every quad.
    fn lanes(
        &mut self,
        width: usize,
        mut body: impl FnMut(&mut Self, usize, usize) -> Option<()>,
    ) -> Option<()> {
        for k in 0..width {
            for quad in 0..4 {
                body(self, k, quad)?;
            }
        }
        Some(())
    }

    /// `dst[k] = a[k] op b[k]` over `width` lanes.
    fn bin(&mut self, op: &MicroOp, width: usize, dst: usize, f: u32) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.b(), k, quad)?;
            simd(&mut e.out, f);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = a[k] op s` (`a_first`) or `s op a[k]`, with `s` a one-lane operand.
    fn bin_s(
        &mut self,
        op: &MicroOp,
        width: usize,
        dst: usize,
        f: u32,
        a_first: bool,
    ) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            let (lhs, rhs) = if a_first {
                ((op.a(), k), (op.b(), 0))
            } else {
                ((op.b(), 0), (op.a(), k))
            };
            e.operand(lhs.0, lhs.1, quad)?;
            e.operand(rhs.0, rhs.1, quad)?;
            simd(&mut e.out, f);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = a[k] * b + c[k]`; `b_off` adds the lane offset to `b` (`K_VFMADD`).
    fn fmadd(&mut self, op: &MicroOp, width: usize, dst: usize, b_off: bool) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.b(), usize::from(b_off) * k, quad)?;
            simd(&mut e.out, F32X4_MUL);
            e.operand(op.c(), k, quad)?;
            simd(&mut e.out, F32X4_ADD);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = f(a[k])` over `width` lanes.
    fn unary(&mut self, op: &MicroOp, width: usize, dst: usize, f: u32) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            simd(&mut e.out, f);
            e.store(dst + k, quad)
        })
    }

    /// GLSL `fract`: `pmin(x - floor(x), 0x3F7FFFFF)`.
    fn fract(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.a(), k, quad)?;
            simd(&mut e.out, F32X4_FLOOR);
            simd(&mut e.out, F32X4_SUB);
            const_v128(&mut e.out, f32::from_bits(0x3F7F_FFFF));
            simd(&mut e.out, F32X4_PMIN);
            e.store(dst + k, quad)
        })
    }

    /// Leaves `(a0*b0 + a1*b1) + a2*b2` on the stack, matching `tape_dot3`.
    fn dot3(&mut self, a: u8, b: u8, quad: usize) -> Option<()> {
        for i in 0..3 {
            self.run3(a, i, quad)?;
            self.run3(b, i, quad)?;
            simd(&mut self.out, F32X4_MUL);
            if i != 0 {
                simd(&mut self.out, F32X4_ADD);
            }
        }
        Some(())
    }

    /// Pushes `1 / sqrt(max(d, 1e-8))` for the 3-lane run `source`.
    fn inv_length(&mut self, source: InvSource, quad: usize) -> Option<()> {
        const_v128(&mut self.out, 1.0);
        for i in 0..3 {
            match source {
                InvSource::Run(a) => {
                    self.run3(a, i, quad)?;
                    self.run3(a, i, quad)?;
                }
                InvSource::Temps(dst) => {
                    let local = temp_local(dst + i, quad);
                    local_get(&mut self.out, local);
                    local_get(&mut self.out, local);
                }
            }
            simd(&mut self.out, F32X4_MUL);
            if i != 0 {
                simd(&mut self.out, F32X4_ADD);
            }
        }
        const_v128(&mut self.out, 1e-8);
        simd(&mut self.out, F32X4_PMAX);
        simd(&mut self.out, F32X4_SQRT);
        simd(&mut self.out, F32X4_DIV);
        Some(())
    }

    /// Normalizes the 3-lane run `a` into `dst..dst+3`, matching `norm3_quad`.
    fn norm3(&mut self, dst: usize, a: u8, quad: usize) -> Option<()> {
        self.inv_length(InvSource::Run(a), quad)?;
        let inv = self.scratch();
        local_set(&mut self.out, inv);
        for i in 0..3 {
            self.run3(a, i, quad)?;
            local_get(&mut self.out, inv);
            simd(&mut self.out, F32X4_MUL);
            self.store(dst + i, quad)?;
        }
        Some(())
    }

    /// Normalizes `a +/- b` into `dst..dst+3`, matching `tape_norm3_bin`.
    fn norm3_bin(&mut self, dst: usize, a: u8, b: u8, sub: bool, quad: usize) -> Option<()> {
        for i in 0..3 {
            self.run3(a, i, quad)?;
            self.run3(b, i, quad)?;
            if sub {
                const_v128(&mut self.out, f32::from_bits(0x8000_0000));
                simd(&mut self.out, V128_XOR);
            }
            simd(&mut self.out, F32X4_ADD);
            local_set(&mut self.out, temp_local(dst + i, quad));
        }
        self.inv_length(InvSource::Temps(dst), quad)?;
        let inv = self.scratch();
        local_set(&mut self.out, inv);
        for i in 0..3 {
            let local = temp_local(dst + i, quad);
            local_get(&mut self.out, local);
            local_get(&mut self.out, inv);
            simd(&mut self.out, F32X4_MUL);
            local_set(&mut self.out, local);
        }
        Some(())
    }

    /// Samples the bound 2D texture through `env.webgl_gale_sample_2d_16`.
    fn sample2d(&mut self, op: &MicroOp, dst: usize) -> Option<()> {
        if dst + 4 > self.ntemps {
            return None;
        }
        for (src, base) in [(op.a(), 0u32), (op.b(), 64u32)] {
            for quad in 0..4 {
                local_get(&mut self.out, LOC_SCRATCH);
                self.operand(src, 0, quad)?;
                simd(&mut self.out, V128_STORE);
                memarg(&mut self.out, 4, base + (quad * 16) as u32);
            }
        }
        local_get(&mut self.out, LOC_CTX);
        i32_const(&mut self.out, u32::from(op.c()));
        for offset in [0u32, 64, 128] {
            local_get(&mut self.out, LOC_SCRATCH);
            if offset != 0 {
                i32_const(&mut self.out, offset);
                self.out.push(I32_ADD);
            }
        }
        self.out.push(CALL);
        leb_u32(&mut self.out, 0);
        for ch in 0..4 {
            for quad in 0..4 {
                let offset = (128 + ch * 64 + quad * 16) as u32;
                load_v128(&mut self.out, LOC_SCRATCH, offset);
                local_set(&mut self.out, temp_local(dst + ch, quad));
            }
        }
        Some(())
    }

    /// `K_LOAD`: loads a contiguous input, uniform or literal run into temporaries.
    fn load_run(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        let base = (usize::from(op.a()) & 63) | (usize::from(op.c()) << 6);
        for k in 0..width {
            let slot = base + k;
            for quad in 0..4 {
                match op.a() >> 6 {
                    SRC_INPUT => {
                        load_v128(&mut self.out, LOC_INPUTS, (slot * 64 + quad * 16) as u32);
                    }
                    SRC_UNIFORM => load32_splat(&mut self.out, LOC_UNIFORMS, (slot * 4) as u32),
                    _ => {
                        let value = self.tape.consts()[slot & (MAX_TAPE_CONSTS - 1)];
                        const_v128(&mut self.out, value);
                    }
                }
                self.store(dst + k, quad)?;
            }
        }
        Some(())
    }

    /// `K_EXT`: the unary and scalar-broadcast extension ops of `tape_ext_dispatch`.
    fn ext(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        let scalar = matches!(op.c(), EXT_ABS | EXT_FLOOR | EXT_FRACT);
        if scalar && width != 1 {
            return None;
        }
        let lanes = if scalar { 1 } else { width };
        match op.c() {
            EXT_ABS | EXT_VABS => self.unary(op, lanes, dst, F32X4_ABS)?,
            EXT_FLOOR | EXT_VFLOOR => self.unary(op, lanes, dst, F32X4_FLOOR)?,
            EXT_FRACT | EXT_VFRACT => self.fract(op, lanes, dst)?,
            EXT_VNEG => self.unary(op, lanes, dst, F32X4_NEG)?,
            EXT_VSQRT => self.unary(op, lanes, dst, F32X4_SQRT)?,
            EXT_VADDS => self.bin_s(op, lanes, dst, F32X4_ADD, true)?,
            EXT_VSUBS => self.bin_s(op, lanes, dst, F32X4_SUB, true)?,
            EXT_VSUBR => self.bin_s(op, lanes, dst, F32X4_SUB, false)?,
            EXT_VMAXS => self.bin_s(op, lanes, dst, F32X4_PMAX, true)?,
            EXT_VMINS => self.bin_s(op, lanes, dst, F32X4_PMIN, true)?,
            EXT_VDIVS => self.bin_s(op, lanes, dst, F32X4_DIV, true)?,
            _ => return None,
        }
        Some(())
    }

    /// Emits one tape op across all four quads.
    fn op(&mut self, op: &MicroOp) -> Option<()> {
        let kind = op.kind();
        let code = kind & 0x1f;
        let width = usize::from((kind >> 5) & 3) + 1;
        let dst = usize::from(op.dst()) & (MAX_TEMPS - 1);
        let fused = kind & 0x80 != 0;
        // `K_NORM3_BIN` reuses bit 7 as its subtract flag and `K_EXT` sets it by definition.
        if fused && !matches!(code, K_NORM3_BIN | K_DOT3_MAX) {
            return None;
        }
        match code {
            K_MOV => self.lanes(1, |e, _, quad| {
                e.operand(op.a(), 0, quad)?;
                e.store(dst, quad)
            })?,
            K_NEG => self.unary(op, 1, dst, F32X4_NEG)?,
            K_ADD | K_VADD => self.bin(op, width, dst, F32X4_ADD)?,
            K_SUB | K_VSUB => self.bin(op, width, dst, F32X4_SUB)?,
            K_MUL | K_VMUL => self.bin(op, width, dst, F32X4_MUL)?,
            K_MULADD | K_VFMADDS => self.fmadd(op, width, dst, false)?,
            K_VFMADD => self.fmadd(op, width, dst, true)?,
            K_DIV => self.bin(op, width, dst, F32X4_DIV)?,
            K_MAX => self.bin(op, width, dst, F32X4_PMAX)?,
            K_MIN => self.bin(op, width, dst, F32X4_PMIN)?,
            K_VMULS => self.bin_s(op, width, dst, F32X4_MUL, true)?,
            K_CLAMP if width == 1 => self.lanes(1, |e, _, quad| {
                e.operand(op.a(), 0, quad)?;
                e.operand(op.b(), 0, quad)?;
                simd(&mut e.out, F32X4_PMAX);
                e.operand(op.c(), 0, quad)?;
                simd(&mut e.out, F32X4_PMIN);
                e.store(dst, quad)
            })?,
            K_SQRT => self.unary(op, 1, dst, F32X4_SQRT)?,
            K_RSQRT => self.lanes(1, |e, _, quad| {
                const_v128(&mut e.out, 1.0);
                e.operand(op.a(), 0, quad)?;
                simd(&mut e.out, F32X4_SQRT);
                simd(&mut e.out, F32X4_DIV);
                e.store(dst, quad)
            })?,
            K_DOT3 => self.lanes(1, |e, _, quad| {
                e.dot3(op.a(), op.b(), quad)?;
                e.store(dst, quad)
            })?,
            K_DOT3_MAX if !fused => self.lanes(1, |e, _, quad| {
                e.dot3(op.a(), op.b(), quad)?;
                e.operand(op.c(), 0, quad)?;
                simd(&mut e.out, F32X4_PMAX);
                e.store(dst, quad)
            })?,
            K_NORM3 if dst + 3 <= self.ntemps => {
                for quad in 0..4 {
                    self.norm3(dst, op.a(), quad)?;
                }
            }
            K_NORM3_BIN if dst + 3 <= self.ntemps => {
                for quad in 0..4 {
                    self.norm3_bin(dst, op.a(), op.b(), fused, quad)?;
                }
            }
            K_SAMPLE2D => self.sample2d(op, dst)?,
            K_LOAD => self.load_run(op, width, dst)?,
            K_DOT3_MAX => self.ext(op, width, dst)?,
            _ => return None,
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;

    const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const FS_TINT: &str = r#"
precision highp float;
varying vec4 v_color;
uniform vec4 u_tint;
void main() { gl_FragColor = v_color * u_tint; }
"#;

    const FS_SAMPLE: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  vec4 t = texture2D(u_tex, v_uv);
  vec4 a = t * 0.5;
  gl_FragColor = vec4(a.rgb, t.a);
}
"#;

    const FS_DISCARD: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { if (v_color.a < 0.5) discard; gl_FragColor = v_color; }
"#;

    const FS_POW: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(pow(v_color.rgb, vec3(2.2)), 1.0); }
"#;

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
