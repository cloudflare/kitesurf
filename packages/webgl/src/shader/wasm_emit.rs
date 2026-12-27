// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Deterministic `MicroTape` -> `wasm32+simd128` module emitter for Gale.
//! `emit_frag_wasm` lowers a recognized fragment tape into one self-contained binary module
//! exporting `shade_batch(ctx_ptr: i32) -> i32`. Any op outside the v1 set returns `None`,
//! so callers fall back to `eval_tape_ops`.

use crate::raster::fast_kernels::{
    recognize_opts, MicroOp, MicroTape, EXT_ABS, EXT_FLOOR, EXT_FRACT, EXT_REFLECT3,
    EXT_SAMPLE_CUBE, EXT_VABS, EXT_VADDS, EXT_VDIVR, EXT_VDIVS, EXT_VFLOOR, EXT_VFRACT, EXT_VMAXS,
    EXT_VMINS, EXT_VNEG, EXT_VSQRT, EXT_VSUBR, EXT_VSUBS, K_ADD, K_AND, K_CLAMP, K_CMP,
    K_DISCARD_CMP, K_DISCARD_IF, K_DIV, K_DOT3, K_DOT3_MAX, K_LOAD, K_MAX, K_MIN, K_MOV, K_MUL,
    K_MULADD, K_NEG, K_NORM3, K_NORM3_BIN, K_POW, K_RSQRT, K_SAMPLE2D, K_SAMPLE2D_MADD,
    K_SAMPLE2D_MULS, K_SELECT, K_SQRT, K_SUB, K_VADD, K_VFMADD, K_VFMADDS, K_VMUL, K_VMULS, K_VSUB,
    MAX_TAPE_CONSTS, MAX_TEMPS, SRC_CONST, SRC_INPUT, SRC_UNIFORM,
};
use crate::shader::gale::{
    build_id, program_digest, EmittedShaderModule, COMPILED_SHADER_ABI_VERSION, CTX_OFF_ACTIVE_PTR,
    CTX_OFF_CUBE_DESCS_PTR, CTX_OFF_DERIV_SCALE, CTX_OFF_DISCARD_MASK_PTR, CTX_OFF_TEX2D_DESCS_PTR,
    GALE_CUBE_DESC_BYTES, GALE_CUBE_FLAG_MIPMAPPED, GALE_CUBE_FLAG_VALID, GALE_CUBE_LEVEL_BYTES,
    GALE_CUBE_LEVEL_RGB565, GALE_LEVEL_RGB565_BIT, GALE_MAX_CUBE_LEVELS, GALE_MAX_CUBE_UNITS,
    GALE_MAX_TEX2D_UNITS, GALE_TEX2D_DESC_BYTES, GALE_TEX2D_FLAG_MIPMAPPED, GALE_TEX2D_FLAG_MIXED,
    GALE_TEX2D_FLAG_NEAREST, GALE_TEX2D_FLAG_RGB565, GALE_TEX2D_FLAG_U8, GALE_TEX2D_FLAG_X_REPEAT,
    GALE_TEX2D_FLAG_Y_FLIP, GALE_TEX2D_FLAG_Y_REPEAT,
};
use crate::shader::ir::CmpOp;
use crate::shader::CompiledProgram;

// Wasm SIMD128 opcodes, all behind the `0xfd` prefix. `pmin`/`pmax` keep the GLSL NaN order
// of `Lane4::min`/`Lane4::max`, which is what `eval_tape_ops` computes.
const V128_LOAD: u32 = 0x00;
const V128_LOAD32_SPLAT: u32 = 0x09;
const V128_STORE: u32 = 0x0b;
const V128_CONST: u32 = 0x0c;
const I32X4_EQ: u32 = 0x37;
const F32X4_EQ: u32 = 0x41;
const F32X4_NE: u32 = 0x42;
const F32X4_LT: u32 = 0x43;
const F32X4_GT: u32 = 0x44;
const F32X4_LE: u32 = 0x45;
const F32X4_GE: u32 = 0x46;
const I8X16_SHUFFLE: u32 = 0x0d;
const I32X4_SPLAT: u32 = 0x11;
const F32X4_SPLAT: u32 = 0x13;
const I32X4_EXTRACT_LANE: u32 = 0x1b;
const I32X4_REPLACE_LANE: u32 = 0x1c;
const I64X2_REPLACE_LANE: u32 = 0x1e;
const F32X4_EXTRACT_LANE: u32 = 0x1f;
const V128_NOT: u32 = 0x4d;
const V128_AND: u32 = 0x4e;
const V128_OR: u32 = 0x50;
const V128_XOR: u32 = 0x51;
const V128_BITSELECT: u32 = 0x52;
const F32X4_FLOOR: u32 = 0x68;
const F32X4_NEAREST: u32 = 0x6a;
const I16X8_EXTEND_LOW_U8X16_U: u32 = 0x89;
const I32X4_ALL_TRUE: u32 = 0xa3;
const I32X4_BITMASK: u32 = 0xa4;
const I32X4_EXTEND_LOW_U16X8_U: u32 = 0xa9;
const I32X4_SHL: u32 = 0xab;
const I32X4_SHR_S: u32 = 0xac;
const I32X4_SHR_U: u32 = 0xad;
const I32X4_ADD: u32 = 0xae;
const I32X4_SUB: u32 = 0xb1;
const I32X4_MUL: u32 = 0xb5;
const I32X4_MIN_S: u32 = 0xb6;
const I32X4_MAX_S: u32 = 0xb8;
const F32X4_ABS: u32 = 0xe0;
const F32X4_NEG: u32 = 0xe1;
const F32X4_SQRT: u32 = 0xe3;
const F32X4_ADD: u32 = 0xe4;
const F32X4_SUB: u32 = 0xe5;
const F32X4_MUL: u32 = 0xe6;
const F32X4_DIV: u32 = 0xe7;
const F32X4_PMIN: u32 = 0xea;
const F32X4_PMAX: u32 = 0xeb;
const I32X4_TRUNC_SAT_F32X4_S: u32 = 0xf8;
const F32X4_CONVERT_I32X4_S: u32 = 0xfa;
const I32X4_RELAXED_TRUNC_F32X4_S: u32 = 0x101;
const F32X4_RELAXED_MADD: u32 = 0x105;
const F32X4_RELAXED_NMADD: u32 = 0x106;
const I32X4_RELAXED_LANESELECT: u32 = 0x10b;
const F32X4_RELAXED_MIN: u32 = 0x10d;
const F32X4_RELAXED_MAX: u32 = 0x10e;

// `shade_batch` local indices: param 0 is `ctx_ptr`, then eight i32 locals, then v128.
const LOC_CTX: u32 = 0;
const LOC_INPUTS: u32 = 1;
const LOC_UNIFORMS: u32 = 2;
const LOC_OUTS: u32 = 3;
const LOC_SCRATCH: u32 = 4;
const LOC_DESCS: u32 = 5;
const LOC_COND: u32 = 6;
const LOC_DISCARD_BITS: u32 = 7;
const LOC_ACTIVE: u32 = 8;
/// First v128 local; physical temp `p` quad `q` lives at `9 + p * 4 + q`.
const LOC_TEMP0: u32 = 9;
/// Scratch v128 local after the physical temp slots, reused within one quad.
const SCRATCH_A: u32 = 0;
const SCRATCH_LOCALS: u32 = 1;
const LOG2_BIAS_BITS: i32 = 0x3f35_04f3;
const LOG2_MIN_POS_BITS: i32 = 0x0080_0000;
const LOG2_MANT_MASK: i32 = 0x007f_ffff;
/// Degree-4 Chebyshev fit of `log2(1 + f) / f` on `[sqrt(0.5) - 1, sqrt(2) - 1]`.
/// Five terms keep `log2` within 2.9e-5 across the range and `pow` within 2.2e-5.
const POW_LOG2_C: [f32; 5] = [
    1.442_640_4,
    -0.720_629_2,
    0.485_737_84,
    -0.389_675_22,
    0.250_287_85,
];
/// Degree-4 Chebyshev fit of `exp2(f)` on `[-0.5, 0.5]`; max error < 3e-6.
const EXP2_C: [f32; 5] = [1.0, 0.693_121, 0.240_223_5, 0.055_921_976, 0.009_666_368];

const I32_TYPE: u8 = 0x7f;
const V128_TYPE: u8 = 0x7b;
const F32_TYPE: u8 = 0x7d;
const LOOP: u8 = 0x03;
const IF: u8 = 0x04;
const ELSE: u8 = 0x05;
const END: u8 = 0x0b;
const BR_IF: u8 = 0x0d;
const CALL: u8 = 0x10;
const DROP: u8 = 0x1a;
const SELECT: u8 = 0x1b;
const LOCAL_GET: u8 = 0x20;
const LOCAL_SET: u8 = 0x21;
const LOCAL_TEE: u8 = 0x22;
const I32_LOAD: u8 = 0x28;
const I64_LOAD: u8 = 0x29;
const I32_LOAD16_U: u8 = 0x2f;
const F32_LOAD: u8 = 0x2a;
const F32_STORE: u8 = 0x38;
const I32_STORE16: u8 = 0x3b;
const I32_CONST: u8 = 0x41;
const F32_CONST: u8 = 0x43;
const I32_EQZ: u8 = 0x45;
const I32_EQ: u8 = 0x46;
const I32_NE: u8 = 0x47;
const I32_LT_S: u8 = 0x48;
const I32_GT_S: u8 = 0x4a;
const F32_EQ: u8 = 0x5b;
const F32_GE: u8 = 0x60;
const I32_ADD: u8 = 0x6a;
const I32_SUB: u8 = 0x6b;
const I32_MUL: u8 = 0x6c;
const I32_AND: u8 = 0x71;
const I32_OR: u8 = 0x72;
const I32_SHL: u8 = 0x74;
const I32_SHR_U: u8 = 0x76;
const F32_ABS: u8 = 0x8b;
const F32_NEG: u8 = 0x8c;
const F32_FLOOR: u8 = 0x8e;
const F32_ADD: u8 = 0x92;
const F32_SUB: u8 = 0x93;
const F32_MUL: u8 = 0x94;
const F32_DIV: u8 = 0x95;
const F32_MAX: u8 = 0x97;
const F32_CONVERT_I32_S: u8 = 0xb2;
const I32_REINTERPRET_F32: u8 = 0xbc;
const FC_PREFIX: u8 = 0xfc;
const I32_TRUNC_SAT_F32_S: u8 = 0x00;
const SIMD: u8 = 0xfd;
/// Normalized scale for the float RGBA8 bilinear path.
const INV_255: f32 = 1.0 / 255.0;
/// Normalized scale for the 5-bit RGB565 red and blue channels.
const INV_31: f32 = 1.0 / 31.0;
/// Normalized scale for the 6-bit RGB565 green channel.
const INV_63: f32 = 1.0 / 63.0;

// `K_CMP` discriminators mirroring `CmpOp`'s `repr(u8)` order.
const CMP_LT: u8 = CmpOp::Lt as u8;
const CMP_LE: u8 = CmpOp::Le as u8;
const CMP_GT: u8 = CmpOp::Gt as u8;
const CMP_GE: u8 = CmpOp::Ge as u8;
const CMP_EQ: u8 = CmpOp::Eq as u8;

/// SIMD comparison for a `K_CMP`/`K_DISCARD_CMP` discriminator; any other code is `ne`.
fn cmp_simd(code: u8) -> u32 {
    match code {
        CMP_LT => F32X4_LT,
        CMP_LE => F32X4_LE,
        CMP_GT => F32X4_GT,
        CMP_GE => F32X4_GE,
        CMP_EQ => F32X4_EQ,
        _ => F32X4_NE,
    }
}

/// Number of temporary lanes `op` writes, matching the tape compiler's lane table.
fn written_lanes(op: &MicroOp) -> usize {
    let kind = op.kind();
    let width = usize::from((kind >> 5) & 3) + 1;
    let fused = kind & 0x80 != 0;
    match kind & 0x1f {
        K_DISCARD_IF | K_DISCARD_CMP => 0,
        K_DOT3 => 1,
        K_DOT3_MAX if !fused => 1,
        K_NORM3 | K_NORM3_BIN => 3,
        K_SAMPLE2D => 4,
        _ => width,
    }
}

/// Returns the compile-time value of operand `src`: a literal slot or a tracked temp.
fn operand_const(tape: &MicroTape, const_regs: &[Option<f32>; MAX_TEMPS], src: u8) -> Option<f32> {
    if src < 64 {
        return const_regs[usize::from(src) & (MAX_TEMPS - 1)];
    }
    if src >> 6 != SRC_CONST {
        return None;
    }
    Some(tape.consts()[usize::from(src) & (MAX_TAPE_CONSTS - 1)])
}

/// Returns `src`'s positive finite constant base when `pow(c, y)` can use `exp2`.
fn const_pow_base(tape: &MicroTape, const_regs: &[Option<f32>; MAX_TEMPS], src: u8) -> Option<f32> {
    let base = operand_const(tape, const_regs, src)?;
    (base.is_finite() && base > 0.0).then_some(base)
}

/// Tracks per-temp constants across one op: constant `K_LOAD` runs write constants,
/// `K_MOV` copies one, and every other write clears its lanes.
fn track_const_regs(tape: &MicroTape, const_regs: &mut [Option<f32>; MAX_TEMPS], op: &MicroOp) {
    let kind = op.kind();
    let lanes = written_lanes(op);
    if lanes == 0 {
        return;
    }
    let dst = usize::from(op.dst()) & (MAX_TEMPS - 1);
    if kind & 0x1f == K_MOV {
        let value = operand_const(tape, const_regs, op.a());
        const_regs[dst] = value;
        for k in 1..lanes {
            const_regs[(dst + k) & (MAX_TEMPS - 1)] = None;
        }
        return;
    }
    for k in 0..lanes {
        const_regs[(dst + k) & (MAX_TEMPS - 1)] = None;
    }
    if kind & 0x1f == K_LOAD && op.a() >> 6 == SRC_CONST {
        let base = (usize::from(op.a()) & 63) | (usize::from(op.c()) << 6);
        for k in 0..lanes {
            let idx = (dst + k) & (MAX_TEMPS - 1);
            const_regs[idx] = Some(tape.consts()[(base + k) & (MAX_TAPE_CONSTS - 1)]);
        }
    }
}

/// Returns whether the tape needs `pow_v128` and `exp2_v128` for its unfused `K_POW` ops.
fn pow_helper_needs(tape: &MicroTape) -> (bool, bool) {
    let mut const_regs = [None; MAX_TEMPS];
    let (mut pow_used, mut exp2_used) = (false, false);
    for op in tape.ops() {
        let kind = op.kind();
        if kind & 0x1f == K_POW && kind & 0x80 == 0 {
            if const_pow_base(tape, &const_regs, op.a()).is_some() {
                exp2_used = true;
            } else {
                pow_used = true;
            }
        }
        track_const_regs(tape, &mut const_regs, op);
    }
    (pow_used, exp2_used)
}

/// Host import and internal helper function indices; `None` when unused.
#[derive(Clone, Copy)]
struct HostFns {
    sample2d: Option<u32>,
    sample_cube: Option<u32>,
    pow_v128: Option<u32>,
    exp2_v128: Option<u32>,
    sample2d_pot: Option<u32>,
    sample_cube_quad: Option<u32>,
}

impl HostFns {
    /// Assigns import indices in the fixed order `sample2d`, `sample_cube`, then the defined
    /// `shade_batch` and helpers `pow_v128`, `exp2_v128`, `sample2d_pot_quad`, `sample_cube_quad`.
    fn for_tape(tape: &MicroTape) -> Self {
        let (mut sample2d_used, mut sample_cube_used) = (false, false);
        for op in tape.ops() {
            let kind = op.kind();
            let bare = kind & 0x9f;
            sample2d_used |=
                bare == K_SAMPLE2D || bare == K_SAMPLE2D_MULS || bare == K_SAMPLE2D_MADD;
            sample_cube_used |=
                kind & 0x1f == K_DOT3_MAX && kind & 0x80 != 0 && op.c() == EXT_SAMPLE_CUBE;
        }
        let (pow_used, exp2_used) = pow_helper_needs(tape);
        let mut next = 0u32;
        let sample2d = Self::assign(sample2d_used, &mut next);
        let sample_cube = Self::assign(sample_cube_used, &mut next);
        next += 1;
        let pow_v128 = Self::assign(pow_used, &mut next);
        let exp2_v128 = Self::assign(exp2_used, &mut next);
        let sample2d_pot = Self::assign(sample2d.is_some(), &mut next);
        let sample_cube_quad = Self::assign(sample_cube.is_some(), &mut next);
        Self {
            sample2d,
            sample_cube,
            pow_v128,
            exp2_v128,
            sample2d_pot,
            sample_cube_quad,
        }
    }

    fn assign(used: bool, next: &mut u32) -> Option<u32> {
        let index = *next;
        *next += u32::from(used);
        used.then_some(index)
    }

    fn count(self) -> u32 {
        u32::from(self.sample2d.is_some()) + u32::from(self.sample_cube.is_some())
    }
}

/// Emits the `shade_batch` module for an already-recognized `MicroTape` (works even after
/// `CompiledShader::compact_for_program` has emptied the wide `ops` vector).
pub(crate) fn emit_tape_wasm(
    program: &CompiledProgram,
    tape: &MicroTape,
) -> Option<EmittedShaderModule> {
    if tape.uses_aux() || tape.uv_delta_count() != 0 {
        return None;
    }
    let hosts = HostFns::for_tape(tape);
    let body = emit_body(tape, hosts)?;
    Some(EmittedShaderModule {
        abi_version: COMPILED_SHADER_ABI_VERSION,
        build_id: build_id(),
        program_digest: program_digest(program),
        inputs: tape.inputs(),
        uniforms: tape.uniforms(),
        has_discard: tape.has_discard(),
        uses_aux: false,
        wasm_bytes: assemble(hosts, &body),
    })
}

/// Emits the `shade_batch` module for `program`, or `None` when the tape uses an op the
/// v1 emitter does not cover.
pub fn emit_frag_wasm(program: &CompiledProgram) -> Option<EmittedShaderModule> {
    let kernel = recognize_opts(program, true, true)?;
    let tape = kernel.micro_tape()?;
    emit_tape_wasm(program, tape)
}

/// Appends one `(i32 * params) -> ()` host type and returns its type index.
fn push_host_type(types: &mut Vec<u8>, params: u8, next_type: &mut u32) -> u32 {
    types.extend_from_slice(&[0x60, params]);
    let end = types.len() + usize::from(params);
    types.resize(end, I32_TYPE);
    types.push(0x00);
    let index = *next_type;
    *next_type += 1;
    index
}

fn push_func_import(imports: &mut Vec<u8>, name: &str, type_index: u32) {
    push_name(imports, "env");
    push_name(imports, name);
    imports.push(0x00);
    leb_u32(imports, type_index);
}

/// Lays out the header and the type, import, function, export and code sections.
fn assemble(hosts: HostFns, body: &[u8]) -> Vec<u8> {
    let mut m = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let pow_body = hosts.pow_v128.map(|_| emit_pow_body());
    let exp2_body = hosts.exp2_v128.map(|_| emit_exp2_body());
    let sample_pot_body = hosts.sample2d_pot.map(|_| emit_sample2d_pot_body());
    let cube_body = hosts.sample_cube_quad.map(|_| emit_sample_cube_body());
    let helper_count = u32::from(pow_body.is_some())
        + u32::from(exp2_body.is_some())
        + u32::from(sample_pot_body.is_some())
        + u32::from(cube_body.is_some());
    let mut types = Vec::new();
    leb_u32(&mut types, 1 + hosts.count() + helper_count);
    types.extend_from_slice(&[0x60, 0x01, I32_TYPE, 0x01, I32_TYPE]);
    let mut next_type = 1u32;
    let mut imports = Vec::new();
    leb_u32(&mut imports, 1 + hosts.count());
    push_name(&mut imports, "env");
    push_name(&mut imports, "memory");
    imports.extend_from_slice(&[0x02, 0x00, 0x01]);
    if hosts.sample2d.is_some() {
        let ty = push_host_type(&mut types, 5, &mut next_type);
        push_func_import(&mut imports, "webgl_gale_sample_2d_16", ty);
    }
    if hosts.sample_cube.is_some() {
        let ty = push_host_type(&mut types, 6, &mut next_type);
        push_func_import(&mut imports, "webgl_gale_sample_cube_16", ty);
    }
    let pow_type = pow_body.as_ref().map(|_| {
        let ty = next_type;
        next_type += 1;
        types.extend_from_slice(&[0x60, 0x02, V128_TYPE, V128_TYPE, 0x01, V128_TYPE]);
        ty
    });
    let exp2_type = exp2_body.as_ref().map(|_| {
        let ty = next_type;
        next_type += 1;
        types.extend_from_slice(&[0x60, 0x01, V128_TYPE, 0x01, V128_TYPE]);
        ty
    });
    let sample_type = sample_pot_body
        .as_ref()
        .map(|_| push_sample_quad_type(&mut types, &mut next_type));
    let cube_type = cube_body
        .as_ref()
        .map(|_| push_sample_cube_type(&mut types, &mut next_type));
    let mut funcs = Vec::new();
    leb_u32(&mut funcs, 1 + helper_count);
    leb_u32(&mut funcs, 0);
    if let Some(ty) = pow_type {
        leb_u32(&mut funcs, ty);
    }
    if let Some(ty) = exp2_type {
        leb_u32(&mut funcs, ty);
    }
    if let Some(ty) = sample_type {
        leb_u32(&mut funcs, ty);
    }
    if let Some(ty) = cube_type {
        leb_u32(&mut funcs, ty);
    }
    section(&mut m, 1, &types);
    section(&mut m, 2, &imports);
    section(&mut m, 3, &funcs);
    let mut exports = Vec::new();
    leb_u32(&mut exports, 1);
    push_name(&mut exports, "shade_batch");
    exports.push(0x00);
    leb_u32(&mut exports, hosts.count());
    section(&mut m, 7, &exports);
    let mut code = Vec::new();
    leb_u32(&mut code, 1 + helper_count);
    push_code_body(&mut code, body);
    if let Some(pow_body) = &pow_body {
        push_code_body(&mut code, pow_body);
    }
    if let Some(exp2_body) = &exp2_body {
        push_code_body(&mut code, exp2_body);
    }
    if let Some(sample_pot_body) = &sample_pot_body {
        push_code_body(&mut code, sample_pot_body);
    }
    if let Some(cube_body) = &cube_body {
        push_code_body(&mut code, cube_body);
    }
    section(&mut m, 10, &code);
    m
}

/// Wasm result vector: four `v128` results from a quad helper.
const QUAD_RESULTS: [u8; 5] = [0x04, V128_TYPE, V128_TYPE, V128_TYPE, V128_TYPE];

/// Appends one `(i32, v128, v128, f32) -> (v128, v128, v128, v128)` quad helper type.
fn push_sample_quad_type(types: &mut Vec<u8>, next_type: &mut u32) -> u32 {
    let ty = *next_type;
    *next_type += 1;
    types.extend_from_slice(&[0x60, 0x04, I32_TYPE, V128_TYPE, V128_TYPE, F32_TYPE]);
    types.extend_from_slice(&QUAD_RESULTS);
    ty
}

/// Appends one `(i32, v128, v128, v128, f32, i32) -> (v128, v128, v128, v128)` cube helper type.
fn push_sample_cube_type(types: &mut Vec<u8>, next_type: &mut u32) -> u32 {
    let ty = *next_type;
    *next_type += 1;
    types.extend_from_slice(&[
        0x60, 0x06, I32_TYPE, V128_TYPE, V128_TYPE, V128_TYPE, F32_TYPE, I32_TYPE,
    ]);
    types.extend_from_slice(&QUAD_RESULTS);
    ty
}

/// Appends one function body preceded by its byte length.
fn push_code_body(code: &mut Vec<u8>, body: &[u8]) {
    leb_u32(code, body.len() as u32);
    code.extend_from_slice(body);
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

/// `i32.const` with signed LEB128 for any immediate, including negative values.
fn i32_const_i(out: &mut Vec<u8>, mut value: i32) {
    out.push(I32_CONST);
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        let sign = byte & 0x40 != 0;
        if (value == 0 && !sign) || (value == -1 && sign) {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Broadcasts an `i32` scalar into four lanes without a 16-byte `v128.const`.
fn splat_i32(out: &mut Vec<u8>, value: i32) {
    i32_const_i(out, value);
    simd(out, I32X4_SPLAT);
}

/// Emits `f32.const` with the exact bits of `value`.
fn f32_const(out: &mut Vec<u8>, value: f32) {
    out.push(F32_CONST);
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

/// Broadcasts an `f32` scalar into four lanes without a 16-byte `v128.const`.
fn splat_f32_val(out: &mut Vec<u8>, value: f32) {
    f32_const(out, value);
    simd(out, F32X4_SPLAT);
}

/// `i8x16.shuffle` with the 16-byte lane mask that selects from two v128 operands.
fn shuffle_mask(out: &mut Vec<u8>, mask: [u8; 16]) {
    simd(out, I8X16_SHUFFLE);
    out.extend_from_slice(&mask);
}

/// Shuffles two v128 locals into one.
fn shuffle_bin(out: &mut Vec<u8>, lhs: u32, rhs: u32, mask: [u8; 16]) {
    local_get(out, lhs);
    local_get(out, rhs);
    shuffle_mask(out, mask);
}

/// `i32.load` from `ptr_local` at `offset`.
fn i32_load_from(out: &mut Vec<u8>, ptr_local: u32, align: u32, offset: u32) {
    local_get(out, ptr_local);
    out.push(I32_LOAD);
    memarg(out, align, offset);
}

/// `f32.load` from `ptr_local` at `offset`.
fn f32_load_from(out: &mut Vec<u8>, ptr_local: u32, align: u32, offset: u32) {
    local_get(out, ptr_local);
    out.push(F32_LOAD);
    memarg(out, align, offset);
}

fn local_get(out: &mut Vec<u8>, index: u32) {
    out.push(LOCAL_GET);
    leb_u32(out, index);
}

fn local_set(out: &mut Vec<u8>, index: u32) {
    out.push(LOCAL_SET);
    leb_u32(out, index);
}

fn local_tee(out: &mut Vec<u8>, index: u32) {
    out.push(LOCAL_TEE);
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

/// Pushes the i32 argument `LOC_SCRATCH + offset`.
fn push_scratch_arg(out: &mut Vec<u8>, offset: u32) {
    local_get(out, LOC_SCRATCH);
    if offset != 0 {
        i32_const(out, offset);
        out.push(I32_ADD);
    }
}

fn const_v128(out: &mut Vec<u8>, value: f32) {
    simd(out, V128_CONST);
    for _ in 0..4 {
        out.extend_from_slice(&value.to_bits().to_le_bytes());
    }
}

/// Physical temp-slot plan for one tape: per-op slot maps and physical slot count.
struct TempPlan {
    maps: Vec<[u8; MAX_TEMPS]>,
    phys_slots: usize,
}

/// Traces temp reads/writes and assigns liveness-packed physical slots. A physical slot is
/// reused once the last reader of its previous value has executed, so individual scalar
/// temp slots map independently instead of keeping one local per tape slot.
fn plan_temp_slots(tape: &MicroTape, hosts: HostFns) -> Option<TempPlan> {
    let ntemps = usize::from(tape.num_temps());
    let identity: [u8; MAX_TEMPS] = core::array::from_fn(|i| i as u8);
    let mut trace = Emit {
        tape,
        out: Vec::new(),
        ntemps,
        hosts,
        phys: identity,
        scratch_base: LOC_TEMP0 + (ntemps * 4) as u32,
        trace: true,
        read_mask: 0,
        write_mask: 0,
        const_regs: [None; MAX_TEMPS],
    };
    let ops = tape.ops();
    let mut reads = Vec::with_capacity(ops.len());
    let mut writes = Vec::with_capacity(ops.len());
    for op in ops {
        trace.read_mask = 0;
        trace.write_mask = 0;
        let start = trace.out.len();
        trace.op(op)?;
        trace.out.truncate(start);
        reads.push(trace.read_mask);
        writes.push(trace.write_mask);
    }
    trace.read_mask = 0;
    let start = trace.out.len();
    for ch in 0..4 {
        trace.operand(tape.out()[ch], 0, 0)?;
    }
    trace.out.truncate(start);
    let out_reads = trace.read_mask;
    let mut current = [usize::MAX; MAX_TEMPS];
    let mut last_use: Vec<usize> = Vec::new();
    for (i, (&read_mask, &write_mask)) in reads.iter().zip(&writes).enumerate() {
        let mut bits = read_mask;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let ev = current[slot];
            if ev != usize::MAX {
                last_use[ev] = last_use[ev].max(i);
            }
        }
        let mut bits = write_mask;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            last_use.push(i);
            current[slot] = last_use.len() - 1;
        }
    }
    let mut bits = out_reads;
    while bits != 0 {
        let slot = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        let ev = current[slot];
        if ev != usize::MAX {
            last_use[ev] = last_use[ev].max(ops.len());
        }
    }
    let mut maps = Vec::with_capacity(ops.len());
    let mut phys = identity;
    let mut free_after = [0usize; MAX_TEMPS];
    let mut phys_slots = 0usize;
    let mut next_ev = 0usize;
    for (i, &write_mask) in writes.iter().enumerate() {
        // Only the fused madd sample reads and rewrites one run in place.
        let in_place = ops[i].kind() & 0x1f == K_SAMPLE2D_MADD;
        let mut bits = write_mask;
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let last = last_use[next_ev];
            next_ev += 1;
            if reads[i] & (1 << slot) != 0 {
                if !in_place {
                    return None;
                }
                free_after[usize::from(phys[slot])] = last;
                continue;
            }
            let chosen = free_after[..phys_slots].iter().position(|&end| end < i);
            let p = match chosen {
                Some(p) => p,
                None => {
                    if phys_slots >= MAX_TEMPS {
                        return None;
                    }
                    let p = phys_slots;
                    phys_slots += 1;
                    p
                }
            };
            free_after[p] = last;
            phys[slot] = p as u8;
        }
        maps.push(phys);
    }
    Some(TempPlan { maps, phys_slots })
}

/// Builds the code body: local groups, prologue, one block per tape op, epilogue.
fn emit_body(tape: &MicroTape, hosts: HostFns) -> Option<Vec<u8>> {
    let plan = plan_temp_slots(tape, hosts)?;
    let ntemps = usize::from(tape.num_temps());
    let mut out = Vec::new();
    leb_u32(&mut out, 2);
    leb_u32(&mut out, 8);
    out.push(I32_TYPE);
    leb_u32(&mut out, (plan.phys_slots * 4) as u32 + SCRATCH_LOCALS);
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
    if tape.has_discard() {
        i32_load_from(&mut out, LOC_CTX, 2, CTX_OFF_ACTIVE_PTR);
        local_set(&mut out, LOC_ACTIVE);
    }
    let identity: [u8; MAX_TEMPS] = core::array::from_fn(|i| i as u8);
    let mut emit = Emit {
        tape,
        out,
        ntemps,
        hosts,
        phys: identity,
        scratch_base: LOC_TEMP0 + (plan.phys_slots * 4) as u32,
        trace: false,
        read_mask: 0,
        write_mask: 0,
        const_regs: [None; MAX_TEMPS],
    };
    for (i, op) in tape.ops().iter().enumerate() {
        emit.phys = plan.maps[i];
        emit.op(op)?;
    }
    if let Some(map) = plan.maps.last() {
        emit.phys = *map;
    }
    for ch in 0..4 {
        for quad in 0..4 {
            local_get(&mut emit.out, LOC_OUTS);
            emit.operand(tape.out()[ch], 0, quad)?;
            simd(&mut emit.out, V128_STORE);
            memarg(&mut emit.out, 4, (ch * 64 + quad * 16) as u32);
        }
    }
    if tape.has_discard() {
        i32_load_from(&mut emit.out, LOC_CTX, 2, CTX_OFF_DISCARD_MASK_PTR);
        local_set(&mut emit.out, LOC_COND);
        local_get(&mut emit.out, LOC_COND);
        emit.out.push(IF);
        emit.out.push(0x40);
        local_get(&mut emit.out, LOC_COND);
        local_get(&mut emit.out, LOC_DISCARD_BITS);
        emit.out.push(I32_STORE16);
        memarg(&mut emit.out, 1, 0);
        emit.out.push(END);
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

/// Emitter state: the tape, its code body, the temporary count, host function indices,
/// physical temp slot map, optional liveness-trace masks and constant-temp tracking.
struct Emit<'a> {
    tape: &'a MicroTape,
    out: Vec<u8>,
    ntemps: usize,
    hosts: HostFns,
    phys: [u8; MAX_TEMPS],
    scratch_base: u32,
    trace: bool,
    read_mask: u32,
    write_mask: u32,
    const_regs: [Option<f32>; MAX_TEMPS],
}

/// Sample result layout consumed by the shared sampler dispatch.
#[derive(Clone, Copy)]
enum Sample2dTarget<'a> {
    Full {
        op: &'a MicroOp,
        dst: usize,
    },
    Fused {
        op: &'a MicroOp,
        dst: usize,
        width: usize,
        madd: bool,
    },
}

impl Emit<'_> {
    /// Local index for temp `temp` quad `quad` under the current physical map.
    fn temp_local(&self, temp: usize, quad: usize) -> u32 {
        LOC_TEMP0 + (usize::from(self.phys[temp]) * 4 + quad) as u32
    }

    /// Scratch v128 local `slot` (`SCRATCH_*`), reused across quads.
    fn scratch_slot(&self, slot: u32) -> u32 {
        self.scratch_base + slot
    }

    /// Pushes the v128 for `op` at run offset `off` and quad `quad`, matching `lane_src`.
    fn operand(&mut self, op: u8, off: usize, quad: usize) -> Option<()> {
        if op < 64 {
            let temp = (usize::from(op) + off) & (MAX_TEMPS - 1);
            if temp >= self.ntemps {
                return None;
            }
            if self.trace {
                self.read_mask |= 1u32 << temp;
            }
            let local = self.temp_local(temp, quad);
            local_get(&mut self.out, local);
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
        if self.trace {
            self.write_mask |= 1u32 << temp;
        }
        let local = self.temp_local(temp, quad);
        local_set(&mut self.out, local);
        Some(())
    }

    /// Scratch v128 local holding a normalizer's reciprocal length.
    fn scratch(&self) -> u32 {
        self.scratch_slot(SCRATCH_A)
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

    /// `dst = a cmp b` for one scalar lane; comparisons produce all-ones/zero masks.
    fn cmp(&mut self, op: &MicroOp, dst: usize) -> Option<()> {
        self.bin(op, 1, dst, cmp_simd(op.c()))
    }

    /// `dst[k] = cond ? t : f`; a vector select reads one `t`/`f` lane per output lane.
    fn select(&mut self, op: &MicroOp, width: usize, dst: usize, vector: bool) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            let off = if vector { k } else { 0 };
            e.operand(op.b(), off, quad)?;
            e.operand(op.c(), off, quad)?;
            e.operand(op.a(), 0, quad)?;
            simd(&mut e.out, V128_BITSELECT);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = a[k] * s - c[k]` for the sub form of a scalar-factored multiply-add.
    fn vfmsub_s(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.b(), 0, quad)?;
            e.operand(op.c(), k, quad)?;
            simd(&mut e.out, F32X4_NEG);
            simd(&mut e.out, F32X4_RELAXED_MADD);
            e.store(dst + k, quad)
        })
    }

    /// Fused multiply chain `a * s1` followed by add, sub, mul or reversed subtract.
    fn vmul_chain(&mut self, op: &MicroOp, width: usize, dst: usize, code: u8) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            if code == K_VMULS {
                e.operand(op.a(), k, quad)?;
                e.operand(op.b(), 0, quad)?;
                e.operand(op.c(), 0, quad)?;
                simd(&mut e.out, F32X4_RELAXED_NMADD);
            } else {
                e.operand(op.a(), k, quad)?;
                e.operand(op.b(), 0, quad)?;
                if code == K_VADD {
                    e.operand(op.c(), 0, quad)?;
                    simd(&mut e.out, F32X4_RELAXED_MADD);
                } else {
                    simd(&mut e.out, F32X4_MUL);
                    e.operand(op.c(), 0, quad)?;
                    let f = match code {
                        K_VSUB => F32X4_SUB,
                        _ => F32X4_MUL,
                    };
                    simd(&mut e.out, f);
                }
            }
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = min(max(a[k], lo), hi)` over `width` lanes.
    fn vec_clamp_s(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.b(), 0, quad)?;
            simd(&mut e.out, F32X4_PMAX);
            e.operand(op.c(), 0, quad)?;
            simd(&mut e.out, F32X4_PMIN);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = a[k] + (b[k] - a[k]) * t` over `width` lanes.
    fn vec_mix_s(&mut self, op: &MicroOp, width: usize, dst: usize) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.b(), k, quad)?;
            e.operand(op.a(), k, quad)?;
            simd(&mut e.out, F32X4_SUB);
            e.operand(op.c(), 0, quad)?;
            e.operand(op.a(), k, quad)?;
            simd(&mut e.out, F32X4_RELAXED_MADD);
            e.store(dst + k, quad)
        })
    }

    /// `dst[k] = a[k] * b + c[k]`; `b_off` adds the lane offset to `b` (`K_VFMADD`).
    fn fmadd(&mut self, op: &MicroOp, width: usize, dst: usize, b_off: bool) -> Option<()> {
        self.lanes(width, |e, k, quad| {
            e.operand(op.a(), k, quad)?;
            e.operand(op.b(), usize::from(b_off) * k, quad)?;
            e.operand(op.c(), k, quad)?;
            simd(&mut e.out, F32X4_RELAXED_MADD);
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
        let acc = self.scratch();
        for i in 0..3 {
            if i == 0 {
                self.run3(a, i, quad)?;
                self.run3(b, i, quad)?;
                simd(&mut self.out, F32X4_MUL);
            } else {
                self.run3(a, i, quad)?;
                self.run3(b, i, quad)?;
                local_get(&mut self.out, acc);
                simd(&mut self.out, F32X4_RELAXED_MADD);
            }
            if i != 2 {
                local_set(&mut self.out, acc);
            }
        }
        Some(())
    }

    /// `i - 2 * dot(n, i) * n` for one quad of a 3-lane run (`EXT_REFLECT3`).
    fn reflect3(&mut self, op: &MicroOp, dst: usize, quad: usize) -> Option<()> {
        if dst + 3 > self.ntemps {
            return None;
        }
        let acc = self.scratch();
        for k in 0..3 {
            self.run3(op.b(), k, quad)?;
            self.run3(op.a(), k, quad)?;
            if k == 0 {
                simd(&mut self.out, F32X4_MUL);
                local_set(&mut self.out, acc);
            } else {
                local_get(&mut self.out, acc);
                simd(&mut self.out, F32X4_RELAXED_MADD);
                if k == 1 {
                    local_set(&mut self.out, acc);
                }
            }
        }
        const_v128(&mut self.out, 2.0);
        simd(&mut self.out, F32X4_MUL);
        local_set(&mut self.out, acc);
        for k in 0..3 {
            local_get(&mut self.out, acc);
            self.run3(op.b(), k, quad)?;
            self.run3(op.a(), k, quad)?;
            simd(&mut self.out, F32X4_RELAXED_NMADD);
            self.store(dst + k, quad)?;
        }
        Some(())
    }

    /// Pushes `1 / sqrt(max(d, 1e-8))` for the 3-lane run `source`.
    fn inv_length(&mut self, source: InvSource, quad: usize) -> Option<()> {
        const_v128(&mut self.out, 1.0);
        let acc = self.scratch();
        for i in 0..3 {
            match source {
                InvSource::Run(a) => {
                    self.run3(a, i, quad)?;
                    self.run3(a, i, quad)?;
                }
                InvSource::Temps(dst) => {
                    let local = self.temp_local(dst + i, quad);
                    local_get(&mut self.out, local);
                    local_get(&mut self.out, local);
                }
            }
            if i == 0 {
                simd(&mut self.out, F32X4_MUL);
                local_set(&mut self.out, acc);
            } else {
                local_get(&mut self.out, acc);
                simd(&mut self.out, F32X4_RELAXED_MADD);
                if i == 1 {
                    local_set(&mut self.out, acc);
                }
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
            self.store(dst + i, quad)?;
        }
        self.inv_length(InvSource::Temps(dst), quad)?;
        let inv = self.scratch();
        local_set(&mut self.out, inv);
        for i in 0..3 {
            let local = self.temp_local(dst + i, quad);
            local_get(&mut self.out, local);
            local_get(&mut self.out, inv);
            simd(&mut self.out, F32X4_MUL);
            local_set(&mut self.out, local);
        }
        Some(())
    }

    /// Samples the bound 2D texture: inline SIMD128 for linear POT U8, RGB565 and mixed
    /// descriptors, host `env.webgl_gale_sample_2d_16` for every other sampler.
    fn sample2d(&mut self, op: &MicroOp, dst: usize) -> Option<()> {
        if dst + 4 > self.ntemps {
            return None;
        }
        let sampler = u32::from(op.c());
        self.sample2d_dispatch(sampler, Sample2dTarget::Full { op, dst })
    }

    /// Fused sample op: scales the first `width` sampled channels by `op.c()` and, for the
    /// madd form, adds the destination run in place.
    fn sample2d_fused(&mut self, op: &MicroOp, width: usize, dst: usize, madd: bool) -> Option<()> {
        if width == 0 || width > 4 || dst + width > self.ntemps {
            return None;
        }
        let sampler = u32::from(op.dst() >> 5);
        self.sample2d_dispatch(
            sampler,
            Sample2dTarget::Fused {
                op,
                dst,
                width,
                madd,
            },
        )
    }

    fn sample2d_dispatch(&mut self, sampler: u32, target: Sample2dTarget<'_>) -> Option<()> {
        let fn_idx = self.hosts.sample2d?;
        let pot_fn = self.hosts.sample2d_pot?;
        if sampler < GALE_MAX_TEX2D_UNITS as u32 {
            // Condition: descs != 0, then `flags & (U8 | RGB565 | MIXED)`.
            local_get(&mut self.out, LOC_CTX);
            self.out.push(I32_LOAD);
            memarg(&mut self.out, 2, CTX_OFF_TEX2D_DESCS_PTR);
            local_set(&mut self.out, LOC_DESCS);
            local_get(&mut self.out, LOC_DESCS);
            i32_const(&mut self.out, 0);
            self.out.push(I32_NE);
            local_set(&mut self.out, LOC_COND);
            local_get(&mut self.out, LOC_COND);
            self.out.push(IF);
            self.out.push(0x40);
            local_get(&mut self.out, LOC_DESCS);
            self.out.push(I32_LOAD);
            memarg(
                &mut self.out,
                2,
                sampler * GALE_TEX2D_DESC_BYTES + GALE_TEX2D_DESC_BYTES - 4,
            );
            i32_const(
                &mut self.out,
                GALE_TEX2D_FLAG_U8 | GALE_TEX2D_FLAG_RGB565 | GALE_TEX2D_FLAG_MIXED,
            );
            self.out.push(I32_AND);
            local_set(&mut self.out, LOC_COND);
            self.out.push(END);
            local_get(&mut self.out, LOC_COND);
            self.out.push(IF);
            self.out.push(0x40);
            // Fast path: sample each quad from the inline descriptor with no host call.
            local_get(&mut self.out, LOC_DESCS);
            i32_const(&mut self.out, sampler * GALE_TEX2D_DESC_BYTES);
            self.out.push(I32_ADD);
            local_set(&mut self.out, LOC_DESCS);
            self.sample2d_inline_target(target, pot_fn)?;
            self.out.push(ELSE);
            self.sample2d_host_target(target, fn_idx)?;
            self.out.push(END);
        } else {
            self.sample2d_host_target(target, fn_idx)?;
        }
        Some(())
    }

    fn sample2d_inline_target(&mut self, target: Sample2dTarget<'_>, helper_fn: u32) -> Option<()> {
        match target {
            Sample2dTarget::Full { op, dst } => self.sample2d_inline(op, dst, helper_fn),
            Sample2dTarget::Fused {
                op,
                dst,
                width,
                madd,
            } => self.sample2d_fused_inline(op, dst, width, madd, helper_fn),
        }
    }

    fn sample2d_host_target(&mut self, target: Sample2dTarget<'_>, fn_idx: u32) -> Option<()> {
        match target {
            Sample2dTarget::Full { op, dst } => self.sample2d_host(op, dst, fn_idx),
            Sample2dTarget::Fused {
                op,
                dst,
                width,
                madd,
            } => self.sample2d_fused_host(op, dst, width, madd, fn_idx),
        }
    }

    /// Calls the inline quad helper at `helper_fn` for each quad and stores its RGBA channels.
    fn sample2d_inline(&mut self, op: &MicroOp, dst: usize, helper_fn: u32) -> Option<()> {
        for quad in 0..4 {
            local_get(&mut self.out, LOC_DESCS);
            self.operand(op.a(), 0, quad)?;
            self.operand(op.b(), 0, quad)?;
            local_get(&mut self.out, LOC_CTX);
            self.out.push(F32_LOAD);
            memarg(&mut self.out, 2, CTX_OFF_DERIV_SCALE);
            self.out.push(CALL);
            leb_u32(&mut self.out, helper_fn);
            // Results arrive in R, G, B, A order, so pop A first.
            for ch in (0..4).rev() {
                self.store(dst + ch, quad)?;
            }
        }
        Some(())
    }

    /// Inline fused sample: folds each quad's sampled channels with the weight and, for madd,
    /// the old destination lanes before dropping unused channels.
    fn sample2d_fused_inline(
        &mut self,
        op: &MicroOp,
        dst: usize,
        width: usize,
        madd: bool,
        helper_fn: u32,
    ) -> Option<()> {
        let weight = self.scratch();
        for quad in 0..4 {
            local_get(&mut self.out, LOC_DESCS);
            self.operand(op.a(), 0, quad)?;
            self.operand(op.b(), 0, quad)?;
            local_get(&mut self.out, LOC_CTX);
            self.out.push(F32_LOAD);
            memarg(&mut self.out, 2, CTX_OFF_DERIV_SCALE);
            self.out.push(CALL);
            leb_u32(&mut self.out, helper_fn);
            // Read the weight before storing channels, in case it aliases the accumulator.
            self.operand(op.c(), 0, quad)?;
            local_set(&mut self.out, weight);
            for ch in (0..4).rev() {
                if ch >= width {
                    self.out.push(DROP);
                    continue;
                }
                local_get(&mut self.out, weight);
                if madd {
                    self.operand((dst + ch) as u8, 0, quad)?;
                }
                simd(
                    &mut self.out,
                    if madd { F32X4_RELAXED_MADD } else { F32X4_MUL },
                );
                self.store(dst + ch, quad)?;
            }
        }
        Some(())
    }

    /// Host fallback: copies `u`/`v` into scratch and calls `webgl_gale_sample_2d_16`.
    fn sample2d_host(&mut self, op: &MicroOp, dst: usize, fn_idx: u32) -> Option<()> {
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
            push_scratch_arg(&mut self.out, offset);
        }
        self.out.push(CALL);
        leb_u32(&mut self.out, fn_idx);
        for ch in 0..4 {
            for quad in 0..4 {
                let offset = (128 + ch * 64 + quad * 16) as u32;
                load_v128(&mut self.out, LOC_SCRATCH, offset);
                self.store(dst + ch, quad)?;
            }
        }
        Some(())
    }

    /// Host fallback for fused samples: folds the host's RGBA results per quad in place.
    fn sample2d_fused_host(
        &mut self,
        op: &MicroOp,
        dst: usize,
        width: usize,
        madd: bool,
        fn_idx: u32,
    ) -> Option<()> {
        for (src, base) in [(op.a(), 0u32), (op.b(), 64u32)] {
            for quad in 0..4 {
                local_get(&mut self.out, LOC_SCRATCH);
                self.operand(src, 0, quad)?;
                simd(&mut self.out, V128_STORE);
                memarg(&mut self.out, 4, base + (quad * 16) as u32);
            }
        }
        local_get(&mut self.out, LOC_CTX);
        i32_const(&mut self.out, u32::from(op.dst() >> 5));
        for offset in [0u32, 64, 128] {
            push_scratch_arg(&mut self.out, offset);
        }
        self.out.push(CALL);
        leb_u32(&mut self.out, fn_idx);
        let weight = self.scratch();
        for quad in 0..4 {
            self.operand(op.c(), 0, quad)?;
            local_set(&mut self.out, weight);
            for ch in 0..width {
                let offset = (128 + ch * 64 + quad * 16) as u32;
                load_v128(&mut self.out, LOC_SCRATCH, offset);
                local_get(&mut self.out, weight);
                if madd {
                    self.operand((dst + ch) as u8, 0, quad)?;
                }
                simd(
                    &mut self.out,
                    if madd { F32X4_RELAXED_MADD } else { F32X4_MUL },
                );
                self.store(dst + ch, quad)?;
            }
        }
        Some(())
    }

    /// Evaluates `dst = a ^ b` through `pow_v128`, or `exp2_v128(y * log2(c))` when the
    /// base is a finite positive compile-time constant.
    fn pow(&mut self, op: &MicroOp, dst: usize) -> Option<()> {
        if dst >= self.ntemps {
            return None;
        }
        if let Some(base) = const_pow_base(self.tape, &self.const_regs, op.a()) {
            return self.pow_const_base(op, dst, base);
        }
        let fn_idx = self.hosts.pow_v128?;
        for quad in 0..4 {
            self.operand(op.a(), 0, quad)?;
            self.operand(op.b(), 0, quad)?;
            self.out.push(CALL);
            leb_u32(&mut self.out, fn_idx);
            self.store(dst, quad)?;
        }
        Some(())
    }

    /// Evaluates `dst = c ^ y` as `exp2_v128(y * log2(c))` for a constant base `c > 0.0`.
    fn pow_const_base(&mut self, op: &MicroOp, dst: usize, base: f32) -> Option<()> {
        let fn_idx = self.hosts.exp2_v128?;
        let scale = base.log2();
        for quad in 0..4 {
            self.operand(op.b(), 0, quad)?;
            splat_f32_val(&mut self.out, scale);
            simd(&mut self.out, F32X4_MUL);
            self.out.push(CALL);
            leb_u32(&mut self.out, fn_idx);
            self.store(dst, quad)?;
        }
        Some(())
    }

    /// Masks the condition on the stack by one quad's active lanes and ORs it into the
    /// discard mask accumulator.
    fn discard_quad_bits(&mut self, quad: usize) -> Option<()> {
        local_get(&mut self.out, LOC_ACTIVE);
        simd(&mut self.out, V128_LOAD);
        memarg(&mut self.out, 4, (quad * 16) as u32);
        simd(&mut self.out, V128_AND);
        simd(&mut self.out, I32X4_BITMASK);
        if quad != 0 {
            i32_const(&mut self.out, (quad * 4) as u32);
            self.out.push(I32_SHL);
        }
        local_get(&mut self.out, LOC_DISCARD_BITS);
        self.out.push(I32_OR);
        local_set(&mut self.out, LOC_DISCARD_BITS);
        Some(())
    }

    /// `K_DISCARD_IF`: masks a lane condition by `active` and ORs it into the discard mask.
    fn discard_if(&mut self, op: &MicroOp) -> Option<()> {
        for quad in 0..4 {
            self.operand(op.a(), 0, quad)?;
            self.discard_quad_bits(quad)?;
        }
        Some(())
    }

    /// `K_DISCARD_CMP`: compares two operands per lane, then masks and ORs like `discard_if`.
    fn discard_cmp(&mut self, op: &MicroOp) -> Option<()> {
        let cmp = cmp_simd(op.c());
        for quad in 0..4 {
            self.operand(op.a(), 0, quad)?;
            self.operand(op.b(), 0, quad)?;
            simd(&mut self.out, cmp);
            self.discard_quad_bits(quad)?;
        }
        Some(())
    }

    /// Samples the bound cube map inline from valid seamless border descriptors, or through
    /// host `env.webgl_gale_sample_cube_16` otherwise.
    fn sample_cube(&mut self, op: &MicroOp, dst: usize) -> Option<()> {
        if dst + 4 > self.ntemps {
            return None;
        }
        let fn_idx = self.hosts.sample_cube?;
        let quad_fn = self.hosts.sample_cube_quad?;
        let sampler = u32::from(op.b());
        if sampler < GALE_MAX_CUBE_UNITS as u32 {
            // Condition: cubes_ptr != 0, then `flags & GALE_CUBE_FLAG_VALID`.
            local_get(&mut self.out, LOC_CTX);
            self.out.push(I32_LOAD);
            memarg(&mut self.out, 2, CTX_OFF_CUBE_DESCS_PTR);
            local_set(&mut self.out, LOC_DESCS);
            local_get(&mut self.out, LOC_DESCS);
            i32_const(&mut self.out, 0);
            self.out.push(I32_NE);
            local_set(&mut self.out, LOC_COND);
            local_get(&mut self.out, LOC_COND);
            self.out.push(IF);
            self.out.push(0x40);
            local_get(&mut self.out, LOC_DESCS);
            i32_const(&mut self.out, sampler * GALE_CUBE_DESC_BYTES);
            self.out.push(I32_ADD);
            local_set(&mut self.out, LOC_DESCS);
            local_get(&mut self.out, LOC_DESCS);
            self.out.push(I32_LOAD);
            memarg(&mut self.out, 2, GALE_CUBE_DESC_BYTES - 8);
            i32_const(&mut self.out, GALE_CUBE_FLAG_VALID);
            self.out.push(I32_AND);
            local_set(&mut self.out, LOC_COND);
            self.out.push(END);
            local_get(&mut self.out, LOC_COND);
            self.out.push(IF);
            self.out.push(0x40);
            for quad in 0..4 {
                local_get(&mut self.out, LOC_DESCS);
                self.operand(op.a(), 0, quad)?;
                self.operand(op.a(), 1, quad)?;
                self.operand(op.a(), 2, quad)?;
                local_get(&mut self.out, LOC_CTX);
                self.out.push(F32_LOAD);
                memarg(&mut self.out, 2, CTX_OFF_DERIV_SCALE);
                push_scratch_arg(&mut self.out, 192);
                self.out.push(CALL);
                leb_u32(&mut self.out, quad_fn);
                for ch in (0..4).rev() {
                    self.store(dst + ch, quad)?;
                }
            }
            self.out.push(ELSE);
            self.sample_cube_host(op, dst, fn_idx)?;
            self.out.push(END);
        } else {
            self.sample_cube_host(op, dst, fn_idx)?;
        }
        Some(())
    }

    /// Host fallback: copies `x`/`y`/`z` into scratch and calls `webgl_gale_sample_cube_16`.
    fn sample_cube_host(&mut self, op: &MicroOp, dst: usize, fn_idx: u32) -> Option<()> {
        for lane in 0..3usize {
            for quad in 0..4 {
                local_get(&mut self.out, LOC_SCRATCH);
                self.operand(op.a(), lane, quad)?;
                simd(&mut self.out, V128_STORE);
                memarg(&mut self.out, 4, (lane * 64 + quad * 16) as u32);
            }
        }
        local_get(&mut self.out, LOC_CTX);
        i32_const(&mut self.out, u32::from(op.b()));
        for offset in [0u32, 64, 128, 192] {
            push_scratch_arg(&mut self.out, offset);
        }
        self.out.push(CALL);
        leb_u32(&mut self.out, fn_idx);
        for ch in 0..4 {
            for quad in 0..4 {
                let offset = (192 + ch * 64 + quad * 16) as u32;
                load_v128(&mut self.out, LOC_SCRATCH, offset);
                self.store(dst + ch, quad)?;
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

    /// `K_EXT`: the extension ops of `tape_ext_dispatch`.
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
            EXT_VDIVR => self.bin_s(op, lanes, dst, F32X4_DIV, false)?,
            EXT_REFLECT3 if width == 3 => {
                for quad in 0..4 {
                    self.reflect3(op, dst, quad)?;
                }
            }
            EXT_SAMPLE_CUBE => self.sample_cube(op, dst)?,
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
        // Bit 7 tags the fused opcodes this emitter covers, plus `K_NORM3_BIN`'s sub flag.
        if fused
            && !matches!(
                code,
                K_NORM3_BIN
                    | K_DOT3_MAX
                    | K_VADD
                    | K_VSUB
                    | K_VMUL
                    | K_VMULS
                    | K_MIN
                    | K_POW
                    | K_SELECT
                    | K_VFMADDS
                    | K_NEG
            )
        {
            return None;
        }
        match code {
            K_MOV => self.lanes(1, |e, _, quad| {
                e.operand(op.a(), 0, quad)?;
                e.store(dst, quad)
            })?,
            K_NEG => self.unary(op, 1, dst, if fused { V128_NOT } else { F32X4_NEG })?,
            K_ADD => self.bin(op, width, dst, F32X4_ADD)?,
            K_SUB => self.bin(op, width, dst, F32X4_SUB)?,
            K_MUL => self.bin(op, width, dst, F32X4_MUL)?,
            K_VADD | K_VSUB | K_VMUL => {
                if fused {
                    self.vmul_chain(op, width, dst, code)?;
                } else {
                    let f = match code {
                        K_VADD => F32X4_ADD,
                        K_VSUB => F32X4_SUB,
                        _ => F32X4_MUL,
                    };
                    self.bin(op, width, dst, f)?;
                }
            }
            K_MULADD => self.fmadd(op, width, dst, false)?,
            K_VFMADDS => {
                if fused {
                    self.vfmsub_s(op, width, dst)?;
                } else {
                    self.fmadd(op, width, dst, false)?;
                }
            }
            K_VFMADD => self.fmadd(op, width, dst, true)?,
            K_DIV => self.bin(op, width, dst, F32X4_DIV)?,
            K_MAX => self.bin(op, width, dst, F32X4_PMAX)?,
            K_MIN => {
                if fused {
                    self.vec_clamp_s(op, width, dst)?;
                } else {
                    self.bin(op, width, dst, F32X4_PMIN)?;
                }
            }
            K_VMULS => {
                if fused {
                    self.vmul_chain(op, width, dst, K_VMULS)?;
                } else {
                    self.bin_s(op, width, dst, F32X4_MUL, true)?;
                }
            }
            K_CMP => self.cmp(op, dst)?,
            K_AND => self.bin(op, 1, dst, V128_AND)?,
            K_SELECT => {
                let lanes = if fused { width } else { 1 };
                self.select(op, lanes, dst, fused)?;
            }
            K_CLAMP if width == 1 => self.lanes(1, |e, _, quad| {
                e.operand(op.a(), 0, quad)?;
                e.operand(op.b(), 0, quad)?;
                simd(&mut e.out, F32X4_PMAX);
                e.operand(op.c(), 0, quad)?;
                simd(&mut e.out, F32X4_PMIN);
                e.store(dst, quad)
            })?,
            K_POW => {
                if fused {
                    self.vec_mix_s(op, width, dst)?;
                } else {
                    self.pow(op, dst)?;
                }
            }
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
            K_SAMPLE2D_MULS => self.sample2d_fused(op, width, dst, false)?,
            K_SAMPLE2D_MADD => self.sample2d_fused(op, width, dst, true)?,
            K_DISCARD_IF => self.discard_if(op)?,
            K_DISCARD_CMP => self.discard_cmp(op)?,
            K_LOAD => self.load_run(op, width, dst)?,
            K_DOT3_MAX => self.ext(op, width, dst)?,
            _ => return None,
        }
        track_const_regs(self.tape, &mut self.const_regs, op);
        Some(())
    }
}

// `pow_v128(base, exp)` locals: params 0/1, then six v128 scratch locals.
const POW_SU: u32 = 2;
const POW_SE: u32 = 3;
const POW_SF: u32 = 4;
const POW_SF2: u32 = 5;
const POW_ST0: u32 = 6;
const POW_ST1: u32 = 7;

/// Emits the degree-4 minimax `exp2` core on `x`: clamps `x` to `[-127, 128]`, splits it
/// around the nearest integer into `x + 1`, evaluates the Estrin polynomial on `x + 2` and
/// `x + 3` with `x + 4` and `x + 5`, and leaves `exp2(x)` on the stack. `x` is overwritten.
fn emit_exp2_ops(out: &mut Vec<u8>, x: u32) {
    let (se, sf, sf2, t0, t1) = (x + 1, x + 2, x + 3, x + 4, x + 5);
    splat_f32_val(out, 128.0);
    local_get(out, x);
    simd(out, F32X4_RELAXED_MIN);
    local_set(out, x);
    splat_f32_val(out, -127.0);
    local_get(out, x);
    simd(out, F32X4_RELAXED_MAX);
    local_set(out, x);
    local_get(out, x);
    simd(out, F32X4_NEAREST);
    local_set(out, se);
    local_get(out, x);
    local_get(out, se);
    simd(out, F32X4_SUB);
    local_set(out, sf);
    local_get(out, sf);
    local_get(out, sf);
    simd(out, F32X4_MUL);
    local_set(out, sf2);
    // Estrin t0 = d2 + d3 f + d4 f2; t1 = d0 + d1 f.
    splat_f32_val(out, EXP2_C[3]);
    local_get(out, sf);
    splat_f32_val(out, EXP2_C[2]);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, t0);
    splat_f32_val(out, EXP2_C[4]);
    local_get(out, sf2);
    local_get(out, t0);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, t0);
    splat_f32_val(out, EXP2_C[1]);
    local_get(out, sf);
    splat_f32_val(out, EXP2_C[0]);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, t1);
    local_get(out, sf2);
    local_get(out, t0);
    local_get(out, t1);
    simd(out, F32X4_RELAXED_MADD);
    local_get(out, se);
    simd(out, I32X4_RELAXED_TRUNC_F32X4_S);
    splat_i32(out, 127);
    simd(out, I32X4_ADD);
    i32_const(out, 23);
    simd(out, I32X4_SHL);
    simd(out, F32X4_MUL);
}

/// Emits the shared `exp2_v128(x)` helper body used by the constant-base `K_POW` fast path.
fn emit_exp2_body() -> Vec<u8> {
    let mut out = Vec::new();
    leb_u32(&mut out, 1);
    leb_u32(&mut out, 5);
    out.push(V128_TYPE);
    emit_exp2_ops(&mut out, 0);
    out.push(END);
    out
}

/// Emits the shared `pow_v128(base, exp)` helper body, matching `Lane4::pow`'s edge cases.
fn emit_pow_body() -> Vec<u8> {
    let mut out = Vec::new();
    leb_u32(&mut out, 1);
    leb_u32(&mut out, 6);
    out.push(V128_TYPE);
    // Fast path: all lanes have base <= 0 and exp != 0, so pow returns 0.0.
    local_get(&mut out, 0);
    splat_f32_val(&mut out, 0.0);
    simd(&mut out, F32X4_LE);
    local_get(&mut out, 1);
    splat_f32_val(&mut out, 0.0);
    simd(&mut out, F32X4_NE);
    simd(&mut out, V128_AND);
    simd(&mut out, I32X4_ALL_TRUE);
    out.push(IF);
    out.push(V128_TYPE);
    const_v128(&mut out, 0.0);
    out.push(ELSE);
    // log2_pos_fast(a): split around sqrt(0.5), then the degree-5 minimax in f = m - 1.
    local_get(&mut out, 0);
    splat_i32(&mut out, LOG2_MIN_POS_BITS);
    simd(&mut out, I32X4_MAX_S);
    splat_i32(&mut out, LOG2_BIAS_BITS);
    simd(&mut out, I32X4_SUB);
    local_set(&mut out, POW_SU);
    local_get(&mut out, POW_SU);
    i32_const(&mut out, 23);
    simd(&mut out, I32X4_SHR_S);
    simd(&mut out, F32X4_CONVERT_I32X4_S);
    local_set(&mut out, POW_SE);
    local_get(&mut out, POW_SU);
    splat_i32(&mut out, LOG2_MANT_MASK);
    simd(&mut out, V128_AND);
    splat_i32(&mut out, LOG2_BIAS_BITS);
    simd(&mut out, I32X4_ADD);
    splat_f32_val(&mut out, 1.0);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, POW_SF);
    local_get(&mut out, POW_SF);
    local_get(&mut out, POW_SF);
    simd(&mut out, F32X4_MUL);
    local_set(&mut out, POW_SF2);
    // Estrin p01 = c0 + c1 f, p23 = c2 + c3 f.
    splat_f32_val(&mut out, POW_LOG2_C[1]);
    local_get(&mut out, POW_SF);
    splat_f32_val(&mut out, POW_LOG2_C[0]);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, POW_ST0);
    splat_f32_val(&mut out, POW_LOG2_C[3]);
    local_get(&mut out, POW_SF);
    splat_f32_val(&mut out, POW_LOG2_C[2]);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, POW_ST1);
    // p2 = madd(f2, c4, p23); p = madd(f2, p2, p01).
    splat_f32_val(&mut out, POW_LOG2_C[4]);
    local_get(&mut out, POW_SF2);
    local_get(&mut out, POW_ST1);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, POW_ST1);
    local_get(&mut out, POW_SF2);
    local_get(&mut out, POW_ST1);
    local_get(&mut out, POW_ST0);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, POW_SU);
    // y = madd(f, p, e).
    local_get(&mut out, POW_SF);
    local_get(&mut out, POW_SU);
    local_get(&mut out, POW_SE);
    simd(&mut out, F32X4_RELAXED_MADD);
    // Keep non-finite inputs unchanged, as log2_pos_fast does.
    local_set(&mut out, POW_SU);
    local_get(&mut out, 0);
    local_get(&mut out, POW_SU);
    local_get(&mut out, 0);
    local_get(&mut out, 0);
    simd(&mut out, F32X4_SUB);
    splat_f32_val(&mut out, 0.0);
    simd(&mut out, F32X4_NE);
    simd(&mut out, I32X4_RELAXED_LANESELECT);
    local_get(&mut out, 1);
    simd(&mut out, F32X4_MUL);
    // exp2: round-to-nearest split and degree-4 polynomial on [-0.5, 0.5].
    local_set(&mut out, POW_SU);
    emit_exp2_ops(&mut out, POW_SU);
    // select(b == 0, 1.0, select(a <= 0, 0.0, raw)), matching Lane4::pow.
    local_set(&mut out, POW_SU);
    splat_f32_val(&mut out, 0.0);
    local_get(&mut out, POW_SU);
    local_get(&mut out, 0);
    splat_f32_val(&mut out, 0.0);
    simd(&mut out, F32X4_LE);
    simd(&mut out, I32X4_RELAXED_LANESELECT);
    local_set(&mut out, POW_SU);
    splat_f32_val(&mut out, 1.0);
    local_get(&mut out, POW_SU);
    local_get(&mut out, 1);
    splat_f32_val(&mut out, 0.0);
    simd(&mut out, F32X4_EQ);
    simd(&mut out, I32X4_RELAXED_LANESELECT);
    out.push(END);
    out.push(END);
    out
}

// `sample2d_pot_quad(desc_ptr, u, v, deriv_scale)` param and local indices.
const HU_DESC: u32 = 0;
const HU_U: u32 = 1;
const HU_V: u32 = 2;
const HU_DERIV: u32 = 3;
/// Horizontal tap adjacency (`x1 == x0 + 1`); slot 4 also keeps the v128 block at index 13.
const HL_ADJ: u32 = 4;
const HL_FLAGS: u32 = 5;
const HL_LEVEL: u32 = 6;
const HL_PIXELS: u32 = 7;
const HL_WMASK: u32 = 8;
const HL_HMASK: u32 = 9;
const HL_WSHIFT: u32 = 10;
const HL_LVL: u32 = 11;
const HL_IS565: u32 = 12;
// Scalar f32 locals follow the shared v128 block so the `HV_*` indices stay unchanged.
const HF_BH: u32 = 45;
const HF_U0: u32 = 46;
const HF_V0: u32 = 47;
const HF_T: u32 = 48;
const HF_RX: u32 = 49;
/// Reuses the `deriv_scale` parameter for `bw` once both axis scales are computed.
const HF_BW: u32 = HU_DERIV;
/// Per-format tap byte shift (1 for RGB565, 2 for U8), after the f32 locals.
const HL_BYTE_SHIFT: u32 = 50;
const HV_A: u32 = 13;
const HV_B: u32 = 14;
const HV_RX: u32 = 15;
const HV_RY: u32 = 16;
const HV_T0: u32 = 17;
const HV_T1: u32 = 18;
const HV_T2: u32 = 19;
const HV_T3: u32 = 20;
const HV_T4: u32 = 21;
const HV_T5: u32 = 22;
const HV_BW: u32 = 23;
const HV_BH: u32 = 24;
const HV_FX: u32 = 25;
const HV_FY: u32 = 26;
const HV_FLX: u32 = 27;
const HV_FLY: u32 = 28;
const HV_AX: u32 = 29;
const HV_AY: u32 = 30;
const HV_X0: u32 = 31;
const HV_X1: u32 = 32;
const HV_Y0: u32 = 33;
const HV_Y1: u32 = 34;
const HV_WM: u32 = 35;
const HV_HM: u32 = 36;
const HV_ADDR0: u32 = 37;
const HV_ADDR1: u32 = 38;
const HV_ADDR2: u32 = 39;
const HV_ADDR3: u32 = 40;
const HV_C00: u32 = 41;
const HV_C10: u32 = 42;
const HV_C01: u32 = 43;
const HV_C11: u32 = 44;
/// Quad helper RGBA output locals, aliasing `HV_T2..=HV_T5` (dead before the blend helpers).
const HO_R: u32 = HV_T2;
const HO_G: u32 = HV_T3;
const HO_B: u32 = HV_T4;
const HO_A: u32 = HV_T5;
/// RGBA output locals in Wasm result order.
const OUT_CHANNELS: [u32; 4] = [HO_R, HO_G, HO_B, HO_A];

/// Emits repeat/clamp wrap for one axis' two tap vectors, selected by `flags & flag`.
fn emit_axis_wrap(out: &mut Vec<u8>, t0: u32, t1: u32, bound: u32, flag: u32) {
    local_get(out, HL_FLAGS);
    i32_const(out, flag);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    local_get(out, t0);
    local_get(out, bound);
    simd(out, V128_AND);
    local_set(out, t0);
    local_get(out, t1);
    local_get(out, bound);
    simd(out, V128_AND);
    local_set(out, t1);
    out.push(ELSE);
    local_get(out, t0);
    splat_i32(out, 0);
    simd(out, I32X4_MAX_S);
    local_get(out, bound);
    simd(out, I32X4_MIN_S);
    local_set(out, t0);
    local_get(out, t1);
    splat_i32(out, 0);
    simd(out, I32X4_MAX_S);
    local_get(out, bound);
    simd(out, I32X4_MIN_S);
    local_set(out, t1);
    out.push(END);
}

/// `dst = y | x` for one POT tap with the row offset already shifted by `w_shift`.
fn emit_tap_index(out: &mut Vec<u8>, y: u32, x: u32, dst: u32) {
    local_get(out, y);
    local_get(out, x);
    simd(out, V128_OR);
    local_set(out, dst);
}

/// Adds `pixels + (tap_index << shift)` to the wrapped index in `addr`.
fn emit_tap_addr_from_index(out: &mut Vec<u8>, addr: u32, pixels: u32, shift: u32) {
    local_get(out, addr);
    local_get(out, shift);
    simd(out, I32X4_SHL);
    local_get(out, pixels);
    simd(out, I32X4_SPLAT);
    simd(out, I32X4_ADD);
    local_set(out, addr);
}

/// Builds one corner's four lanes from per-lane byte addresses with `load` at `align`.
fn emit_gather(out: &mut Vec<u8>, addr: u32, dst: u32, load: u8, align: u32) {
    splat_i32(out, 0);
    for lane in 0..4u8 {
        local_get(out, addr);
        simd(out, I32X4_EXTRACT_LANE);
        out.push(lane);
        out.push(load);
        memarg(out, align, 0);
        simd(out, I32X4_REPLACE_LANE);
        out.push(lane);
    }
    local_set(out, dst);
}

/// One packed channel's field shift/mask (`0` skips the mask) and float scale.
#[derive(Clone, Copy)]
struct ChannelField {
    shift: u32,
    mask: u32,
    scale: f32,
}

/// One RGB565 channel's low/high field spec across packed pair words and float scale.
#[derive(Clone, Copy)]
struct PairChannel {
    lo_shift: u32,
    lo_mask: u32,
    hi_shift: u32,
    hi_mask: u32,
    scale: f32,
}

/// RGB565 channels read straight from pair words: low texel in bits 0..16, high in 16..32.
const RGB565_PAIR_CHANNELS: [PairChannel; 3] = [
    // Red: low `(w >> 11) & 0x1f`, high `w >> 27`, normalized by 1 / 31.
    PairChannel {
        lo_shift: 11,
        lo_mask: 0x1f,
        hi_shift: 27,
        hi_mask: 0,
        scale: INV_31,
    },
    // Green: low `(w >> 5) & 0x3f`, high `(w >> 21) & 0x3f`, normalized by 1 / 63.
    PairChannel {
        lo_shift: 5,
        lo_mask: 0x3f,
        hi_shift: 21,
        hi_mask: 0x3f,
        scale: INV_63,
    },
    // Blue: low `w & 0x1f`, high `(w >> 16) & 0x1f`, normalized by 1 / 31.
    PairChannel {
        lo_shift: 0,
        lo_mask: 0x1f,
        hi_shift: 16,
        hi_mask: 0x1f,
        scale: INV_31,
    },
];

const U8_CHANNELS: [ChannelField; 4] = [
    // R, G, B and A bytes of a little-endian RGBA8 word, normalized by 1 / 255.
    ChannelField {
        shift: 0,
        mask: 0xff,
        scale: INV_255,
    },
    ChannelField {
        shift: 8,
        mask: 0xff,
        scale: INV_255,
    },
    ChannelField {
        shift: 16,
        mask: 0xff,
        scale: INV_255,
    },
    ChannelField {
        shift: 24,
        mask: 0,
        scale: INV_255,
    },
];

/// Extracts one packed channel field of `src` (`shift`/`mask`) as raw `f32x4` lanes in `dst`.
fn emit_extract_field(out: &mut Vec<u8>, src: u32, shift: u32, mask: u32, dst: u32) {
    local_get(out, src);
    if shift != 0 {
        i32_const(out, shift);
        simd(out, I32X4_SHR_U);
    }
    if mask != 0 {
        splat_i32(out, mask as i32);
        simd(out, V128_AND);
    }
    simd(out, F32X4_CONVERT_I32X4_S);
    local_set(out, dst);
}

/// Extracts one packed channel field of `src` and scales it into `dst` as `f32x4`.
fn emit_scaled_field(out: &mut Vec<u8>, src: u32, shift: u32, mask: u32, scale: f32, dst: u32) {
    emit_extract_field(out, src, shift, mask, dst);
    local_get(out, dst);
    splat_f32_val(out, scale);
    simd(out, F32X4_MUL);
    local_set(out, dst);
}

/// Rewrites `dst` as `dst + (hi - dst) * w` through a relaxed fused multiply-add.
fn emit_lerp_into(out: &mut Vec<u8>, dst: u32, hi: u32, w: u32) {
    local_get(out, hi);
    local_get(out, dst);
    simd(out, F32X4_SUB);
    local_get(out, w);
    local_get(out, dst);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, dst);
}

/// Blends one channel's four `(src, shift, mask)` taps into `dst`.
fn emit_channel_fields(
    out: &mut Vec<u8>,
    ax: u32,
    ay: u32,
    dst: u32,
    scale: f32,
    fields: [(u32, u32, u32); 4],
) {
    let [(s0, sh0, m0), (s1, sh1, m1), (s2, sh2, m2), (s3, sh3, m3)] = fields;
    emit_extract_field(out, s0, sh0, m0, HV_A);
    emit_extract_field(out, s1, sh1, m1, HV_B);
    emit_lerp_into(out, HV_A, HV_B, ax);
    emit_extract_field(out, s2, sh2, m2, HV_RX);
    emit_extract_field(out, s3, sh3, m3, HV_RY);
    emit_lerp_into(out, HV_RX, HV_RY, ax);
    emit_lerp_into(out, HV_A, HV_RX, ay);
    local_get(out, HV_A);
    splat_f32_val(out, scale);
    simd(out, F32X4_MUL);
    local_set(out, dst);
}

/// Blends one extracted channel across the four separate tap words into `dst`.
fn emit_channel(out: &mut Vec<u8>, ch: ChannelField, ax: u32, ay: u32, dst: u32) {
    let (shift, mask) = (ch.shift, ch.mask);
    emit_channel_fields(
        out,
        ax,
        ay,
        dst,
        ch.scale,
        [
            (HV_C00, shift, mask),
            (HV_C10, shift, mask),
            (HV_C01, shift, mask),
            (HV_C11, shift, mask),
        ],
    );
}

/// Blends one RGB565 channel read directly from pair words `HV_T0`/`HV_T1` into `dst`.
fn emit_pair_channel(out: &mut Vec<u8>, ch: PairChannel, ax: u32, ay: u32, dst: u32) {
    emit_channel_fields(
        out,
        ax,
        ay,
        dst,
        ch.scale,
        [
            (HV_T0, ch.lo_shift, ch.lo_mask),
            (HV_T0, ch.hi_shift, ch.hi_mask),
            (HV_T1, ch.lo_shift, ch.lo_mask),
            (HV_T1, ch.hi_shift, ch.hi_mask),
        ],
    );
}

/// Gathers four addressed taps `HV_ADDR0..=HV_ADDR3` into `HV_C00..=HV_C11`.
fn emit_gather_4(out: &mut Vec<u8>, load: u8, align: u32) {
    emit_gather(out, HV_ADDR0, HV_C00, load, align);
    emit_gather(out, HV_ADDR1, HV_C10, load, align);
    emit_gather(out, HV_ADDR2, HV_C01, load, align);
    emit_gather(out, HV_ADDR3, HV_C11, load, align);
}

/// Loads four RGB565 horizontal pairs at `addr` into `dst` as packed low/high texel words.
fn emit_gather_rgb565_pair_row(out: &mut Vec<u8>, addr: u32, dst: u32) {
    splat_i32(out, 0);
    for lane in 0..4u8 {
        local_get(out, addr);
        simd(out, I32X4_EXTRACT_LANE);
        out.push(lane);
        out.push(I32_LOAD);
        memarg(out, 1, 0);
        simd(out, I32X4_REPLACE_LANE);
        out.push(lane);
    }
    local_set(out, dst);
}

/// Pair-gathers an adjacent RGB565 quad from addressed taps `HV_ADDR0` and `HV_ADDR2`.
fn emit_gather_rgb565_pairs(out: &mut Vec<u8>) {
    emit_gather_rgb565_pair_row(out, HV_ADDR0, HV_T0);
    emit_gather_rgb565_pair_row(out, HV_ADDR2, HV_T1);
}

/// Packs separately gathered RGB565 texels `HV_C00..=HV_C11` into pair words `HV_T0`/`HV_T1`.
fn emit_pack_rgb565_pairs(out: &mut Vec<u8>) {
    for (word, low, high) in [(HV_T0, HV_C00, HV_C10), (HV_T1, HV_C01, HV_C11)] {
        local_get(out, high);
        i32_const(out, 16);
        simd(out, I32X4_SHL);
        local_get(out, low);
        simd(out, V128_OR);
        local_set(out, word);
    }
}

/// Loads four RGBA8 horizontal pairs at `addr`; shuffles left/right texels into `c0`/`c1`.
fn emit_gather_u8_pair_row(out: &mut Vec<u8>, addr: u32, c0: u32, c1: u32) {
    for (first, tmp) in [(0u8, HV_T0), (2u8, HV_T1)] {
        splat_i32(out, 0);
        for lane in 0..2u8 {
            local_get(out, addr);
            simd(out, I32X4_EXTRACT_LANE);
            out.push(first + lane);
            out.push(I64_LOAD);
            memarg(out, 2, 0);
            simd(out, I64X2_REPLACE_LANE);
            out.push(lane);
        }
        local_set(out, tmp);
    }
    shuffle_bin(
        out,
        HV_T0,
        HV_T1,
        [0, 1, 2, 3, 8, 9, 10, 11, 16, 17, 18, 19, 24, 25, 26, 27],
    );
    local_set(out, c0);
    shuffle_bin(
        out,
        HV_T0,
        HV_T1,
        [4, 5, 6, 7, 12, 13, 14, 15, 20, 21, 22, 23, 28, 29, 30, 31],
    );
    local_set(out, c1);
}

/// Pair-gathers an adjacent RGBA8 quad from addressed taps `HV_ADDR0` and `HV_ADDR2`.
fn emit_gather_u8_pairs(out: &mut Vec<u8>) {
    emit_gather_u8_pair_row(out, HV_ADDR0, HV_C00, HV_C10);
    emit_gather_u8_pair_row(out, HV_ADDR2, HV_C01, HV_C11);
}

/// Blends the gathered RGB565 pair words into RGBA channel locals with alpha 1.
fn emit_blend_rgb565(out: &mut Vec<u8>, ax: u32, ay: u32, dst: [u32; 4]) {
    for (ch, out_ch) in RGB565_PAIR_CHANNELS.iter().copied().zip(dst) {
        emit_pair_channel(out, ch, ax, ay, out_ch);
    }
    const_v128(out, 1.0);
    local_set(out, dst[3]);
}

/// Blends the gathered RGBA8 taps into RGBA channel locals.
fn emit_blend_u8(out: &mut Vec<u8>, ax: u32, ay: u32, dst: [u32; 4]) {
    for (ch, out_ch) in U8_CHANNELS.iter().copied().zip(dst) {
        emit_channel(out, ch, ax, ay, out_ch);
    }
}

/// Unpacks nearest RGB565 texel words in `HV_C00` into RGBA locals with alpha 1.
fn emit_nearest_rgb565(out: &mut Vec<u8>, dst: [u32; 4]) {
    for (ch, out_ch) in RGB565_PAIR_CHANNELS.iter().copied().zip(dst) {
        emit_scaled_field(out, HV_C00, ch.lo_shift, ch.lo_mask, ch.scale, out_ch);
    }
    const_v128(out, 1.0);
    local_set(out, dst[3]);
}

/// Unpacks nearest RGBA8 texel words in `HV_C00` into RGBA locals.
fn emit_nearest_u8(out: &mut Vec<u8>, dst: [u32; 4]) {
    for (ch, out_ch) in U8_CHANNELS.iter().copied().zip(dst) {
        emit_scaled_field(out, HV_C00, ch.shift, ch.mask, ch.scale, out_ch);
    }
}

/// Pushes the four RGBA output locals as the quad helper's `v128` results.
fn push_quad_results(out: &mut Vec<u8>) {
    for dst in OUT_CHANNELS {
        local_get(out, dst);
    }
}

/// Emits the 2D quad gather for one format: pair loads when adjacent, full 4-tap on seams.
fn emit_sample2d_gather(
    out: &mut Vec<u8>,
    load: u8,
    align: u32,
    pairs: fn(&mut Vec<u8>),
    after_seam: Option<fn(&mut Vec<u8>)>,
) {
    local_get(out, HL_ADJ);
    out.push(IF);
    out.push(0x40);
    pairs(out);
    out.push(ELSE);
    emit_tap_addr_from_index(out, HV_ADDR1, HL_PIXELS, HL_BYTE_SHIFT);
    emit_tap_addr_from_index(out, HV_ADDR3, HL_PIXELS, HL_BYTE_SHIFT);
    emit_gather_4(out, load, align);
    if let Some(finish) = after_seam {
        finish(out);
    }
    out.push(END);
}

/// Emits the shared quad prefix: mip LOD, level descriptor and per-level format.
fn emit_sample2d_mip_prefix() -> Vec<u8> {
    let mut out = Vec::new();
    i32_load_from(&mut out, HU_DESC, 2, 204);
    local_set(&mut out, HL_FLAGS);
    // Flip `v` for top-down levels; squared gradients keep the mip LOD unchanged.
    local_get(&mut out, HL_FLAGS);
    i32_const(&mut out, GALE_TEX2D_FLAG_Y_FLIP);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    splat_f32_val(&mut out, 1.0);
    local_get(&mut out, HU_V);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, HU_V);
    out.push(END);
    // Mip LOD: bw/bh are level-0 dimensions scaled by the coarse derivative factor.
    local_get(&mut out, HL_FLAGS);
    i32_const(&mut out, GALE_TEX2D_FLAG_MIPMAPPED);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    f32_load_from(&mut out, HU_DESC, 2, 196);
    local_get(&mut out, HU_DERIV);
    out.push(F32_MUL);
    local_set(&mut out, HF_BH);
    f32_load_from(&mut out, HU_DESC, 2, 192);
    local_get(&mut out, HU_DERIV);
    out.push(F32_MUL);
    local_set(&mut out, HF_BW);
    // Scalar rho from lanes 1-0 (x) and 2-0 (y), matching an affine quad's gradients.
    emit_extract_lane_f32(&mut out, HU_U, 0, HF_U0);
    emit_extract_lane_f32(&mut out, HU_V, 0, HF_V0);
    push_lane_f32(&mut out, HU_U, 1);
    local_get(&mut out, HF_U0);
    out.push(F32_SUB);
    local_get(&mut out, HF_BW);
    out.push(F32_MUL);
    local_tee(&mut out, HF_T);
    local_get(&mut out, HF_T);
    out.push(F32_MUL);
    push_lane_f32(&mut out, HU_V, 1);
    local_get(&mut out, HF_V0);
    out.push(F32_SUB);
    local_get(&mut out, HF_BH);
    out.push(F32_MUL);
    local_tee(&mut out, HF_T);
    local_get(&mut out, HF_T);
    out.push(F32_MUL);
    out.push(F32_ADD);
    local_set(&mut out, HF_RX);
    push_lane_f32(&mut out, HU_U, 2);
    local_get(&mut out, HF_U0);
    out.push(F32_SUB);
    local_get(&mut out, HF_BW);
    out.push(F32_MUL);
    local_tee(&mut out, HF_T);
    local_get(&mut out, HF_T);
    out.push(F32_MUL);
    push_lane_f32(&mut out, HU_V, 2);
    local_get(&mut out, HF_V0);
    out.push(F32_SUB);
    local_get(&mut out, HF_BH);
    out.push(F32_MUL);
    local_tee(&mut out, HF_T);
    local_get(&mut out, HF_T);
    out.push(F32_MUL);
    out.push(F32_ADD);
    local_get(&mut out, HF_RX);
    out.push(F32_MAX);
    // Clamp NaN and zero to MIN_POSITIVE before reading the exponent field.
    local_tee(&mut out, HF_RX);
    out.push(I32_REINTERPRET_F32);
    i32_const_i(&mut out, LOG2_MIN_POS_BITS);
    local_get(&mut out, HF_RX);
    f32_const(&mut out, f32::MIN_POSITIVE);
    out.push(F32_GE);
    out.push(SELECT);
    // Nearest mip level from rho^2: ((bits >> 23) - 126).max(0) >> 1, capped at max_level.
    i32_const(&mut out, 23);
    out.push(I32_SHR_U);
    i32_const(&mut out, 126);
    out.push(I32_SUB);
    local_set(&mut out, HL_LVL);
    i32_const(&mut out, 0);
    local_get(&mut out, HL_LVL);
    local_get(&mut out, HL_LVL);
    i32_const(&mut out, 0);
    out.push(I32_LT_S);
    out.push(SELECT);
    i32_const(&mut out, 1);
    out.push(I32_SHR_U);
    local_tee(&mut out, HL_LVL);
    i32_load_from(&mut out, HU_DESC, 2, 200);
    local_tee(&mut out, HL_LEVEL);
    local_get(&mut out, HL_LVL);
    local_get(&mut out, HL_LEVEL);
    out.push(I32_LT_S);
    out.push(SELECT);
    local_set(&mut out, HL_LVL);
    out.push(ELSE);
    i32_const(&mut out, 0);
    local_set(&mut out, HL_LVL);
    out.push(END);
    // Level descriptor at desc + lvl * 16.
    local_get(&mut out, HU_DESC);
    local_get(&mut out, HL_LVL);
    i32_const(&mut out, 4);
    out.push(I32_SHL);
    out.push(I32_ADD);
    local_set(&mut out, HL_LEVEL);
    i32_load_from(&mut out, HL_LEVEL, 2, 0);
    local_set(&mut out, HL_PIXELS);
    i32_load_from(&mut out, HL_LEVEL, 2, 4);
    local_set(&mut out, HL_WMASK);
    i32_load_from(&mut out, HL_LEVEL, 2, 8);
    local_set(&mut out, HL_HMASK);
    i32_load_from(&mut out, HL_LEVEL, 2, 12);
    local_set(&mut out, HL_WSHIFT);
    // Per-level format bit is bit 31; the shift is `w_shift & 31`.
    local_get(&mut out, HL_WSHIFT);
    i32_const_i(&mut out, GALE_LEVEL_RGB565_BIT as i32);
    out.push(I32_AND);
    local_set(&mut out, HL_IS565);
    local_get(&mut out, HL_WSHIFT);
    i32_const(&mut out, 31);
    out.push(I32_AND);
    local_set(&mut out, HL_WSHIFT);
    // Tap byte shift: 1 for RGB565, 2 for U8, derived from the per-level format bit.
    local_get(&mut out, HL_IS565);
    out.push(I32_EQZ);
    i32_const(&mut out, 1);
    out.push(I32_ADD);
    local_set(&mut out, HL_BYTE_SHIFT);
    out
}

/// Emits the linear POT tap prefix: bilinear coordinates, wraps and indices.
fn emit_sample2d_linear_prefix(out: &mut Vec<u8>) {
    // fx = u * (w_mask + 1) - 0.5, fy = v * (h_mask + 1) - 0.5.
    local_get(out, HU_U);
    local_get(out, HL_WMASK);
    i32_const(out, 1);
    out.push(I32_ADD);
    out.push(F32_CONVERT_I32_S);
    simd(out, F32X4_SPLAT);
    splat_f32_val(out, -0.5);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, HV_FX);
    local_get(out, HU_V);
    local_get(out, HL_HMASK);
    i32_const(out, 1);
    out.push(I32_ADD);
    out.push(F32_CONVERT_I32_S);
    simd(out, F32X4_SPLAT);
    splat_f32_val(out, -0.5);
    simd(out, F32X4_RELAXED_MADD);
    local_set(out, HV_FY);
    local_get(out, HV_FX);
    simd(out, F32X4_FLOOR);
    local_set(out, HV_FLX);
    local_get(out, HV_FX);
    local_get(out, HV_FLX);
    simd(out, F32X4_SUB);
    local_set(out, HV_AX);
    local_get(out, HV_FY);
    simd(out, F32X4_FLOOR);
    local_set(out, HV_FLY);
    local_get(out, HV_FY);
    local_get(out, HV_FLY);
    simd(out, F32X4_SUB);
    local_set(out, HV_AY);
    local_get(out, HV_FLX);
    simd(out, I32X4_TRUNC_SAT_F32X4_S);
    local_set(out, HV_X0);
    local_get(out, HV_X0);
    splat_i32(out, 1);
    simd(out, I32X4_ADD);
    local_set(out, HV_X1);
    local_get(out, HV_FLY);
    simd(out, I32X4_TRUNC_SAT_F32X4_S);
    local_set(out, HV_Y0);
    local_get(out, HV_Y0);
    splat_i32(out, 1);
    simd(out, I32X4_ADD);
    local_set(out, HV_Y1);
    local_get(out, HL_WMASK);
    simd(out, I32X4_SPLAT);
    local_set(out, HV_WM);
    local_get(out, HL_HMASK);
    simd(out, I32X4_SPLAT);
    local_set(out, HV_HM);
    // Repeat axes mask; clamp axes min/max into `[0, mask]`.
    let both_repeat = GALE_TEX2D_FLAG_X_REPEAT | GALE_TEX2D_FLAG_Y_REPEAT;
    local_get(out, HL_FLAGS);
    i32_const(out, both_repeat);
    out.push(I32_AND);
    i32_const(out, both_repeat);
    out.push(I32_EQ);
    out.push(IF);
    out.push(0x40);
    for (taps, bound) in [
        (HV_X0, HV_WM),
        (HV_X1, HV_WM),
        (HV_Y0, HV_HM),
        (HV_Y1, HV_HM),
    ] {
        local_get(out, taps);
        local_get(out, bound);
        simd(out, V128_AND);
        local_set(out, taps);
    }
    out.push(ELSE);
    emit_axis_wrap(out, HV_X0, HV_X1, HV_WM, GALE_TEX2D_FLAG_X_REPEAT);
    emit_axis_wrap(out, HV_Y0, HV_Y1, HV_HM, GALE_TEX2D_FLAG_Y_REPEAT);
    out.push(END);
    // Horizontal pairs are adjacent in memory iff `x1 == x0 + 1` after both wraps.
    local_get(out, HV_X1);
    local_get(out, HV_X0);
    splat_i32(out, 1);
    simd(out, I32X4_ADD);
    simd(out, I32X4_EQ);
    simd(out, I32X4_ALL_TRUE);
    local_set(out, HL_ADJ);
    // Both x taps share each row offset: shift y0 and y1 by w_shift once.
    for y in [HV_Y0, HV_Y1] {
        local_get(out, y);
        local_get(out, HL_WSHIFT);
        simd(out, I32X4_SHL);
        local_set(out, y);
    }
    emit_tap_index(out, HV_Y0, HV_X0, HV_ADDR0);
    emit_tap_index(out, HV_Y0, HV_X1, HV_ADDR1);
    emit_tap_index(out, HV_Y1, HV_X0, HV_ADDR2);
    emit_tap_index(out, HV_Y1, HV_X1, HV_ADDR3);
}

/// Emits repeat/clamp wrap for one nearest tap vector, selected by `flags & flag`.
fn emit_nearest_axis_wrap(out: &mut Vec<u8>, tap: u32, bound: u32, flag: u32) {
    local_get(out, HL_FLAGS);
    i32_const(out, flag);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    local_get(out, tap);
    local_get(out, bound);
    simd(out, V128_AND);
    local_set(out, tap);
    out.push(ELSE);
    local_get(out, tap);
    splat_i32(out, 0);
    simd(out, I32X4_MAX_S);
    local_get(out, bound);
    simd(out, I32X4_MIN_S);
    local_set(out, tap);
    out.push(END);
}

/// Emits the nearest POT tap prefix: `floor(uv * size)` truncated, wrapped and addressed.
fn emit_sample2d_nearest_prefix(out: &mut Vec<u8>) {
    for (coord, mask, tap, bound, flag) in [
        (HU_U, HL_WMASK, HV_X0, HV_WM, GALE_TEX2D_FLAG_X_REPEAT),
        (HU_V, HL_HMASK, HV_Y0, HV_HM, GALE_TEX2D_FLAG_Y_REPEAT),
    ] {
        local_get(out, coord);
        local_get(out, mask);
        i32_const(out, 1);
        out.push(I32_ADD);
        out.push(F32_CONVERT_I32_S);
        simd(out, F32X4_SPLAT);
        simd(out, F32X4_MUL);
        simd(out, F32X4_FLOOR);
        simd(out, I32X4_TRUNC_SAT_F32X4_S);
        local_set(out, tap);
        local_get(out, mask);
        simd(out, I32X4_SPLAT);
        local_set(out, bound);
        emit_nearest_axis_wrap(out, tap, bound, flag);
    }
    // Shift the row index once, then combine with x and scale to a byte address.
    local_get(out, HV_Y0);
    local_get(out, HL_WSHIFT);
    simd(out, I32X4_SHL);
    local_set(out, HV_Y0);
    emit_tap_index(out, HV_Y0, HV_X0, HV_ADDR0);
    emit_tap_addr_from_index(out, HV_ADDR0, HL_PIXELS, HL_BYTE_SHIFT);
}

/// Emits the unified `sample2d_pot_quad` helper body: one POT quad sample selecting the
/// nearest or bilinear path and, per level, U8 or RGB565 unpacking.
fn emit_sample2d_pot_body() -> Vec<u8> {
    let mut out = Vec::new();
    leb_u32(&mut out, 4);
    // Nine i32 locals keep the shared v128 `HV_*` indices at 13 as in `sample_cube_quad`;
    // the byte-shift i32 local follows the f32 block at index 50.
    leb_u32(&mut out, 9);
    out.push(I32_TYPE);
    leb_u32(&mut out, 32);
    out.push(V128_TYPE);
    leb_u32(&mut out, 5);
    out.push(F32_TYPE);
    leb_u32(&mut out, 1);
    out.push(I32_TYPE);
    out.extend_from_slice(&emit_sample2d_mip_prefix());
    local_get(&mut out, HL_FLAGS);
    i32_const(&mut out, GALE_TEX2D_FLAG_NEAREST);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    emit_sample2d_nearest_prefix(&mut out);
    local_get(&mut out, HL_IS565);
    out.push(IF);
    out.push(0x40);
    emit_gather(&mut out, HV_ADDR0, HV_C00, I32_LOAD16_U, 1);
    emit_nearest_rgb565(&mut out, OUT_CHANNELS);
    out.push(ELSE);
    emit_gather(&mut out, HV_ADDR0, HV_C00, I32_LOAD, 0);
    emit_nearest_u8(&mut out, OUT_CHANNELS);
    out.push(END);
    out.push(ELSE);
    emit_sample2d_linear_prefix(&mut out);
    // Left-column tap addresses are shared by the pair hot path and the seam gather.
    emit_tap_addr_from_index(&mut out, HV_ADDR0, HL_PIXELS, HL_BYTE_SHIFT);
    emit_tap_addr_from_index(&mut out, HV_ADDR2, HL_PIXELS, HL_BYTE_SHIFT);
    local_get(&mut out, HL_IS565);
    out.push(IF);
    out.push(0x40);
    emit_sample2d_gather(
        &mut out,
        I32_LOAD16_U,
        1,
        emit_gather_rgb565_pairs,
        Some(emit_pack_rgb565_pairs),
    );
    emit_blend_rgb565(&mut out, HV_AX, HV_AY, OUT_CHANNELS);
    out.push(ELSE);
    emit_sample2d_gather(&mut out, I32_LOAD, 0, emit_gather_u8_pairs, None);
    emit_blend_u8(&mut out, HV_AX, HV_AY, OUT_CHANNELS);
    out.push(END);
    out.push(END);
    push_quad_results(&mut out);
    out.push(END);
    out
}

// `sample_cube_quad(desc_ptr, x, y, z, deriv_scale, scratch_ptr)` params and locals; the
// scratch pointer is only used by the cross-face fallback. V128 locals start at 13 like
// `sample2d_pot_quad` so the shared gather/blend helpers reuse `HV_*`; the fast path
// aliases those slots before they run.
const CQ_DESC: u32 = 0;
const CQ_X: u32 = 1;
const CQ_Y: u32 = 2;
const CQ_Z: u32 = 3;
const CQ_DERIV: u32 = 4;
const CQ_OUT: u32 = 5;
const CQ_FLAGS: u32 = 6;
const CQ_LVL: u32 = 7;
const CQ_FACE: u32 = 8;
const CQ_LEVEL: u32 = 9;
const CQ_PTR: u32 = 10;
const CQ_SIZE: u32 = 11;
const CQ_STRIDE: u32 = 12;
const CQ_LFLAGS: u32 = 45;
const CQ_LANE: u32 = 46;
const CQ_BX: u32 = 47;
const CQ_BY: u32 = 48;
const CQ_IDX: u32 = 49;
const CQ_ADDR: u32 = 50;
const CQ_T0: u32 = 51;
const CQ_TEMP: u32 = 52;
const CQ_MA: u32 = 53;
const CQ_TMP: u32 = 54;
const CQ_D1: u32 = 55;
const CQ_D2: u32 = 56;
const CQ_RX: u32 = 57;
const CQ_RY: u32 = 58;
const CQ_RZ: u32 = 59;
const CQ_AX: u32 = 60;
const CQ_AY: u32 = 61;
const CQ_AZ: u32 = 62;
const CQ_SC: u32 = 63;
const CQ_TC: u32 = 64;
const CQ_A: u32 = 65;
const CQ_B: u32 = 66;
// Fallback tap words reuse i32 locals that are dead after the per-lane tap index.
const CQ_W0: u32 = CQ_FLAGS;
const CQ_W1: u32 = CQ_T0;
const CQ_W2: u32 = CQ_BX;
const CQ_W3: u32 = CQ_BY;
// Fast-path format and tap byte-shift locals aliasing fallback-only `CQ_BX`/`CQ_BY`.
const CQ_FMT: u32 = CQ_BX;
const CQ_SHIFT: u32 = CQ_BY;
// Fast-path v128 aliases, all dead before the shared gather/blend helpers reuse them.
const FQ_AX: u32 = HV_A;
const FQ_AY: u32 = HV_B;
const FQ_AZ: u32 = HV_RX;
const FQ_SC: u32 = HV_RY;
const FQ_TC: u32 = HV_T0;
const FQ_MA: u32 = HV_T1;
const FQ_INV: u32 = HV_T2;
const FQ_S: u32 = HV_T3;
const FQ_T: u32 = HV_T4;
const FQ_SIZEF: u32 = HV_T5;
const FQ_FX: u32 = HV_BW;
const FQ_FY: u32 = HV_BH;
const FQ_FLX: u32 = HV_FX;
const FQ_FLY: u32 = HV_FY;
const FQ_BX: u32 = HV_FLX;
const FQ_BY: u32 = HV_FLY;

/// Pushes f32 lane `lane` of v128 local `src` on the stack.
fn push_lane_f32(out: &mut Vec<u8>, src: u32, lane: u8) {
    local_get(out, src);
    simd(out, F32X4_EXTRACT_LANE);
    out.push(lane);
}

/// Extracts f32 lane `lane` of `src` into f32 local `dst`.
fn emit_extract_lane_f32(out: &mut Vec<u8>, src: u32, lane: u8, dst: u32) {
    push_lane_f32(out, src, lane);
    local_set(out, dst);
}

/// Emits `i32.trunc_sat_f32_s` for the f32 on top of the stack.
fn emit_trunc_sat_f32_s(out: &mut Vec<u8>) {
    out.push(FC_PREFIX);
    out.push(I32_TRUNC_SAT_F32_S);
}

/// Adds `(axis[lane] - base)^2` into `acc`, initializing it on the first axis.
fn emit_lod_delta_sq(out: &mut Vec<u8>, axis: u32, base: u32, lane: u8, acc: u32, first: bool) {
    emit_extract_lane_f32(out, axis, lane, CQ_TMP);
    local_get(out, CQ_TMP);
    local_get(out, base);
    out.push(F32_SUB);
    local_set(out, CQ_TMP);
    local_get(out, CQ_TMP);
    local_get(out, CQ_TMP);
    out.push(F32_MUL);
    if !first {
        local_get(out, acc);
        out.push(F32_ADD);
    }
    local_set(out, acc);
}

/// Clamps the i32 local `local` into `[0, CQ_SIZE]`.
fn emit_clamp_cube_tap(out: &mut Vec<u8>, local: u32) {
    i32_const(out, 0);
    local_get(out, local);
    local_get(out, local);
    i32_const(out, 0);
    out.push(I32_LT_S);
    out.push(SELECT);
    local_set(out, local);
    local_get(out, CQ_SIZE);
    local_get(out, local);
    local_get(out, local);
    local_get(out, CQ_SIZE);
    out.push(I32_GT_S);
    out.push(SELECT);
    local_set(out, local);
}

/// Appends one cube border tap word at `ptr + ((idx + dx + dy * stride) << byte_shift)`.
fn emit_cube_tap_word(
    out: &mut Vec<u8>,
    dx: bool,
    dy: bool,
    load: u8,
    align: u32,
    byte_shift: u32,
) {
    local_get(out, CQ_IDX);
    if dy {
        local_get(out, CQ_STRIDE);
        out.push(I32_ADD);
    }
    if dx {
        i32_const(out, 1);
        out.push(I32_ADD);
    }
    if byte_shift != 0 {
        i32_const(out, byte_shift);
        out.push(I32_SHL);
    }
    local_get(out, CQ_PTR);
    out.push(I32_ADD);
    out.push(load);
    memarg(out, align, 0);
}

/// Pushes `all_true(a op1 b & c op2 d)` for the uniform dominant-axis test.
fn emit_dom_cond(out: &mut Vec<u8>, a: u32, b: u32, op1: u32, c: u32, d: u32, op2: u32) {
    local_get(out, a);
    local_get(out, b);
    simd(out, op1);
    local_get(out, c);
    local_get(out, d);
    simd(out, op2);
    simd(out, V128_AND);
    simd(out, I32X4_ALL_TRUE);
}

/// Pushes `all_true(axis >= 0)` (or `< 0`) for the uniform face-sign test.
fn emit_sign_uniform(out: &mut Vec<u8>, axis: u32, ge: bool) {
    local_get(out, axis);
    splat_i32(out, 0);
    simd(out, if ge { F32X4_GE } else { F32X4_LT });
    simd(out, I32X4_ALL_TRUE);
}

/// Assigns the fast-path face code plus `(sc, tc, ma)` for one inside-face branch.
fn emit_set_face(
    out: &mut Vec<u8>,
    face: u32,
    sc: u32,
    sc_neg: bool,
    tc: u32,
    tc_neg: bool,
    ma: u32,
) {
    i32_const(out, face);
    local_set(out, CQ_FACE);
    local_get(out, sc);
    if sc_neg {
        simd(out, F32X4_NEG);
    }
    local_set(out, FQ_SC);
    local_get(out, tc);
    if tc_neg {
        simd(out, F32X4_NEG);
    }
    local_set(out, FQ_TC);
    local_get(out, ma);
    local_set(out, FQ_MA);
}

/// Expands the RGB565 tap word on the stack into its replicated RGBA8 word in `dst`.
fn emit_expand565_word(out: &mut Vec<u8>, dst: u32, tmp: u32) {
    local_set(out, tmp);
    // r8 = ((w >> 11) * 33) >> 2.
    local_get(out, tmp);
    i32_const(out, 11);
    out.push(I32_SHR_U);
    i32_const(out, 33);
    out.push(I32_MUL);
    i32_const(out, 2);
    out.push(I32_SHR_U);
    local_set(out, dst);
    // g8 = (((w >> 5) & 0x3f) * 65) >> 4, shifted into byte 1.
    local_get(out, tmp);
    i32_const(out, 5);
    out.push(I32_SHR_U);
    i32_const(out, 0x3f);
    out.push(I32_AND);
    i32_const(out, 65);
    out.push(I32_MUL);
    i32_const(out, 4);
    out.push(I32_SHR_U);
    i32_const(out, 8);
    out.push(I32_SHL);
    local_get(out, dst);
    out.push(I32_OR);
    local_set(out, dst);
    // b8 = ((w & 0x1f) * 33) >> 2, shifted into byte 2 with alpha 0xff.
    local_get(out, tmp);
    i32_const(out, 0x1f);
    out.push(I32_AND);
    i32_const(out, 33);
    out.push(I32_MUL);
    i32_const(out, 2);
    out.push(I32_SHR_U);
    i32_const(out, 16);
    out.push(I32_SHL);
    local_get(out, dst);
    out.push(I32_OR);
    i32_const_i(out, 0xff00_0000u32 as i32);
    out.push(I32_OR);
    local_set(out, dst);
}

/// Emits the internal `sample_cube_quad` helper: seamless bordered cube sampling with a
/// shared-face 4-lane fast path and a per-lane cross-face fallback.
fn emit_sample_cube_body() -> Vec<u8> {
    let mut out = Vec::new();
    leb_u32(&mut out, 4);
    leb_u32(&mut out, 7);
    out.push(I32_TYPE);
    leb_u32(&mut out, 32);
    out.push(V128_TYPE);
    leb_u32(&mut out, 8);
    out.push(I32_TYPE);
    leb_u32(&mut out, 14);
    out.push(F32_TYPE);
    i32_load_from(&mut out, CQ_DESC, 2, GALE_CUBE_DESC_BYTES - 8);
    local_set(&mut out, CQ_FLAGS);
    i32_const(&mut out, 0);
    local_set(&mut out, CQ_LVL);
    // Quad LOD from direction-space deltas and the major-axis scale.
    local_get(&mut out, CQ_FLAGS);
    i32_const(&mut out, GALE_CUBE_FLAG_MIPMAPPED);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    emit_extract_lane_f32(&mut out, CQ_X, 0, CQ_RX);
    emit_extract_lane_f32(&mut out, CQ_Y, 0, CQ_RY);
    emit_extract_lane_f32(&mut out, CQ_Z, 0, CQ_RZ);
    local_get(&mut out, CQ_RX);
    out.push(F32_ABS);
    local_get(&mut out, CQ_RY);
    out.push(F32_ABS);
    out.push(F32_MAX);
    local_get(&mut out, CQ_RZ);
    out.push(F32_ABS);
    out.push(F32_MAX);
    f32_const(&mut out, 1e-30);
    out.push(F32_MAX);
    local_set(&mut out, CQ_MA);
    // inv_ma = 0.5 / ma; scale = inv_ma^2 * (base_size * deriv_scale)^2.
    f32_const(&mut out, 0.5);
    local_get(&mut out, CQ_MA);
    out.push(F32_DIV);
    local_set(&mut out, CQ_MA);
    local_get(&mut out, CQ_MA);
    local_get(&mut out, CQ_MA);
    out.push(F32_MUL);
    local_set(&mut out, CQ_MA);
    f32_load_from(&mut out, CQ_DESC, 2, GALE_CUBE_DESC_BYTES - 16);
    local_get(&mut out, CQ_DERIV);
    out.push(F32_MUL);
    local_set(&mut out, CQ_TMP);
    local_get(&mut out, CQ_TMP);
    local_get(&mut out, CQ_TMP);
    out.push(F32_MUL);
    local_get(&mut out, CQ_MA);
    out.push(F32_MUL);
    local_set(&mut out, CQ_MA);
    for (axis, base) in [(CQ_X, CQ_RX), (CQ_Y, CQ_RY), (CQ_Z, CQ_RZ)] {
        emit_lod_delta_sq(&mut out, axis, base, 1, CQ_D1, axis == CQ_X);
    }
    for (axis, base) in [(CQ_X, CQ_RX), (CQ_Y, CQ_RY), (CQ_Z, CQ_RZ)] {
        emit_lod_delta_sq(&mut out, axis, base, 2, CQ_D2, axis == CQ_X);
    }
    local_get(&mut out, CQ_D1);
    local_get(&mut out, CQ_D2);
    out.push(F32_MAX);
    local_get(&mut out, CQ_MA);
    out.push(F32_MUL);
    local_set(&mut out, CQ_D1);
    // lvl = clamp(((bits(rho_sq) >> 23) - 126) >> 1, 0, max_level).
    local_get(&mut out, CQ_D1);
    out.push(I32_REINTERPRET_F32);
    local_set(&mut out, CQ_T0);
    local_get(&mut out, CQ_T0);
    i32_const(&mut out, 23);
    out.push(I32_SHR_U);
    i32_const(&mut out, 126);
    out.push(I32_SUB);
    local_set(&mut out, CQ_T0);
    i32_const(&mut out, 0);
    local_get(&mut out, CQ_T0);
    local_get(&mut out, CQ_T0);
    i32_const(&mut out, 0);
    out.push(I32_LT_S);
    out.push(SELECT);
    local_set(&mut out, CQ_T0);
    local_get(&mut out, CQ_T0);
    i32_const(&mut out, 1);
    out.push(I32_SHR_U);
    local_set(&mut out, CQ_T0);
    i32_load_from(&mut out, CQ_DESC, 2, GALE_CUBE_DESC_BYTES - 12);
    local_set(&mut out, CQ_LVL);
    local_get(&mut out, CQ_LVL);
    local_get(&mut out, CQ_T0);
    local_get(&mut out, CQ_T0);
    local_get(&mut out, CQ_LVL);
    out.push(I32_GT_S);
    out.push(SELECT);
    local_set(&mut out, CQ_LVL);
    out.push(END);
    // Fast path: all four lanes share one face and a finite, non-tiny major axis.
    local_get(&mut out, CQ_X);
    simd(&mut out, F32X4_ABS);
    local_set(&mut out, FQ_AX);
    local_get(&mut out, CQ_Y);
    simd(&mut out, F32X4_ABS);
    local_set(&mut out, FQ_AY);
    local_get(&mut out, CQ_Z);
    simd(&mut out, F32X4_ABS);
    local_set(&mut out, FQ_AZ);
    i32_const_i(&mut out, -1);
    local_set(&mut out, CQ_FACE);
    emit_dom_cond(&mut out, FQ_AX, FQ_AY, F32X4_GE, FQ_AX, FQ_AZ, F32X4_GE);
    out.push(IF);
    out.push(0x40);
    emit_sign_uniform(&mut out, CQ_X, true);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 0, CQ_Z, true, CQ_Y, true, FQ_AX);
    out.push(ELSE);
    emit_sign_uniform(&mut out, CQ_X, false);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 1, CQ_Z, false, CQ_Y, true, FQ_AX);
    out.push(END);
    out.push(END);
    out.push(ELSE);
    emit_dom_cond(&mut out, FQ_AY, FQ_AX, F32X4_GT, FQ_AY, FQ_AZ, F32X4_GE);
    out.push(IF);
    out.push(0x40);
    emit_sign_uniform(&mut out, CQ_Y, true);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 2, CQ_X, false, CQ_Z, false, FQ_AY);
    out.push(ELSE);
    emit_sign_uniform(&mut out, CQ_Y, false);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 3, CQ_X, false, CQ_Z, true, FQ_AY);
    out.push(END);
    out.push(END);
    out.push(ELSE);
    emit_dom_cond(&mut out, FQ_AZ, FQ_AX, F32X4_GT, FQ_AZ, FQ_AY, F32X4_GT);
    out.push(IF);
    out.push(0x40);
    emit_sign_uniform(&mut out, CQ_Z, true);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 4, CQ_X, false, CQ_Y, true, FQ_AZ);
    out.push(ELSE);
    emit_sign_uniform(&mut out, CQ_Z, false);
    out.push(IF);
    out.push(0x40);
    emit_set_face(&mut out, 5, CQ_X, true, CQ_Y, true, FQ_AZ);
    out.push(END);
    out.push(END);
    out.push(END);
    out.push(END);
    out.push(END);
    // Guard zero, tiny and non-finite major axes before taking the fast path.
    local_get(&mut out, CQ_FACE);
    i32_const_i(&mut out, -1);
    out.push(I32_GT_S);
    local_get(&mut out, FQ_MA);
    splat_f32_val(&mut out, 1e-30);
    simd(&mut out, F32X4_GE);
    local_get(&mut out, FQ_MA);
    local_get(&mut out, FQ_MA);
    simd(&mut out, F32X4_SUB);
    splat_i32(&mut out, 0);
    simd(&mut out, F32X4_EQ);
    simd(&mut out, V128_AND);
    simd(&mut out, I32X4_ALL_TRUE);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    // Load the selected face level once, then compute all four lanes in v128.
    local_get(&mut out, CQ_DESC);
    local_get(&mut out, CQ_FACE);
    i32_const(&mut out, GALE_MAX_CUBE_LEVELS as u32);
    out.push(I32_MUL);
    local_get(&mut out, CQ_LVL);
    out.push(I32_ADD);
    i32_const(&mut out, GALE_CUBE_LEVEL_BYTES);
    out.push(I32_MUL);
    out.push(I32_ADD);
    local_set(&mut out, CQ_LEVEL);
    i32_load_from(&mut out, CQ_LEVEL, 2, 0);
    local_set(&mut out, CQ_PTR);
    i32_load_from(&mut out, CQ_LEVEL, 2, 4);
    local_set(&mut out, CQ_SIZE);
    i32_load_from(&mut out, CQ_LEVEL, 2, 8);
    local_set(&mut out, CQ_STRIDE);
    i32_load_from(&mut out, CQ_LEVEL, 2, 12);
    local_set(&mut out, CQ_LFLAGS);
    splat_f32_val(&mut out, 0.5);
    local_get(&mut out, FQ_MA);
    splat_f32_val(&mut out, 1e-30);
    simd(&mut out, F32X4_PMAX);
    simd(&mut out, F32X4_DIV);
    local_set(&mut out, FQ_INV);
    local_get(&mut out, FQ_SC);
    local_get(&mut out, FQ_INV);
    splat_f32_val(&mut out, 0.5);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, FQ_S);
    local_get(&mut out, FQ_TC);
    local_get(&mut out, FQ_INV);
    splat_f32_val(&mut out, 0.5);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, FQ_T);
    local_get(&mut out, CQ_SIZE);
    out.push(F32_CONVERT_I32_S);
    simd(&mut out, F32X4_SPLAT);
    local_set(&mut out, FQ_SIZEF);
    local_get(&mut out, FQ_S);
    local_get(&mut out, FQ_SIZEF);
    simd(&mut out, F32X4_MUL);
    splat_f32_val(&mut out, 0.5);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, FQ_FX);
    local_get(&mut out, FQ_T);
    local_get(&mut out, FQ_SIZEF);
    simd(&mut out, F32X4_MUL);
    splat_f32_val(&mut out, 0.5);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, FQ_FY);
    local_get(&mut out, FQ_FX);
    simd(&mut out, F32X4_FLOOR);
    local_set(&mut out, FQ_FLX);
    local_get(&mut out, FQ_FY);
    simd(&mut out, F32X4_FLOOR);
    local_set(&mut out, FQ_FLY);
    local_get(&mut out, FQ_FX);
    local_get(&mut out, FQ_FLX);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, HV_AX);
    local_get(&mut out, FQ_FY);
    local_get(&mut out, FQ_FLY);
    simd(&mut out, F32X4_SUB);
    local_set(&mut out, HV_AY);
    // Clamp tap bases into [0, size]; the padded stride keeps x+1 adjacent on every row.
    local_get(&mut out, FQ_FLX);
    simd(&mut out, I32X4_TRUNC_SAT_F32X4_S);
    splat_i32(&mut out, 1);
    simd(&mut out, I32X4_ADD);
    splat_i32(&mut out, 0);
    simd(&mut out, I32X4_MAX_S);
    local_get(&mut out, CQ_SIZE);
    simd(&mut out, I32X4_SPLAT);
    simd(&mut out, I32X4_MIN_S);
    local_set(&mut out, FQ_BX);
    local_get(&mut out, FQ_FLY);
    simd(&mut out, I32X4_TRUNC_SAT_F32X4_S);
    splat_i32(&mut out, 1);
    simd(&mut out, I32X4_ADD);
    splat_i32(&mut out, 0);
    simd(&mut out, I32X4_MAX_S);
    local_get(&mut out, CQ_SIZE);
    simd(&mut out, I32X4_SPLAT);
    simd(&mut out, I32X4_MIN_S);
    local_set(&mut out, FQ_BY);
    local_get(&mut out, FQ_BY);
    local_get(&mut out, CQ_STRIDE);
    simd(&mut out, I32X4_SPLAT);
    simd(&mut out, I32X4_MUL);
    local_get(&mut out, FQ_BX);
    simd(&mut out, I32X4_ADD);
    local_set(&mut out, HV_ADDR0);
    local_get(&mut out, HV_ADDR0);
    local_get(&mut out, CQ_STRIDE);
    simd(&mut out, I32X4_SPLAT);
    simd(&mut out, I32X4_ADD);
    local_set(&mut out, HV_ADDR2);
    // Tap byte shift: 1 for RGB565, 2 for U8; the format flag is stored in `CQ_FMT`.
    local_get(&mut out, CQ_LFLAGS);
    i32_const(&mut out, GALE_CUBE_LEVEL_RGB565);
    out.push(I32_AND);
    local_tee(&mut out, CQ_FMT);
    out.push(I32_EQZ);
    i32_const(&mut out, 1);
    out.push(I32_ADD);
    local_set(&mut out, CQ_SHIFT);
    emit_tap_addr_from_index(&mut out, HV_ADDR0, CQ_PTR, CQ_SHIFT);
    emit_tap_addr_from_index(&mut out, HV_ADDR2, CQ_PTR, CQ_SHIFT);
    local_get(&mut out, CQ_FMT);
    out.push(IF);
    out.push(0x40);
    emit_gather_rgb565_pairs(&mut out);
    emit_blend_rgb565(&mut out, HV_AX, HV_AY, OUT_CHANNELS);
    out.push(ELSE);
    emit_gather_u8_pairs(&mut out);
    emit_blend_u8(&mut out, HV_AX, HV_AY, OUT_CHANNELS);
    out.push(END);
    out.push(ELSE);
    // Cross-face fallback: stage directions and channel planes through `scratch_ptr`.
    for (offset, local) in [(0u32, CQ_X), (16, CQ_Y), (32, CQ_Z)] {
        local_get(&mut out, CQ_OUT);
        local_get(&mut out, local);
        simd(&mut out, V128_STORE);
        memarg(&mut out, 4, offset);
    }
    i32_const(&mut out, 0);
    local_set(&mut out, CQ_LANE);
    out.push(LOOP);
    out.push(0x40);
    // base = scratch_ptr + lane * 4.
    local_get(&mut out, CQ_OUT);
    local_get(&mut out, CQ_LANE);
    i32_const(&mut out, 2);
    out.push(I32_SHL);
    out.push(I32_ADD);
    local_set(&mut out, CQ_ADDR);
    f32_load_from(&mut out, CQ_ADDR, 2, 0);
    local_set(&mut out, CQ_RX);
    f32_load_from(&mut out, CQ_ADDR, 2, 16);
    local_set(&mut out, CQ_RY);
    f32_load_from(&mut out, CQ_ADDR, 2, 32);
    local_set(&mut out, CQ_RZ);
    // Exact GLES face selection and face-local (sc, tc, ma).
    local_get(&mut out, CQ_RX);
    out.push(F32_ABS);
    local_set(&mut out, CQ_AX);
    local_get(&mut out, CQ_RY);
    out.push(F32_ABS);
    local_set(&mut out, CQ_AY);
    local_get(&mut out, CQ_RZ);
    out.push(F32_ABS);
    local_set(&mut out, CQ_AZ);
    local_get(&mut out, CQ_AX);
    local_get(&mut out, CQ_AY);
    out.push(F32_GE);
    local_get(&mut out, CQ_AX);
    local_get(&mut out, CQ_AZ);
    out.push(F32_GE);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    local_get(&mut out, CQ_RX);
    f32_const(&mut out, 0.0);
    out.push(F32_GE);
    out.push(IF);
    out.push(0x40);
    i32_const(&mut out, 0);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RZ);
    out.push(F32_NEG);
    local_set(&mut out, CQ_SC);
    out.push(ELSE);
    i32_const(&mut out, 1);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RZ);
    local_set(&mut out, CQ_SC);
    out.push(END);
    local_get(&mut out, CQ_RY);
    out.push(F32_NEG);
    local_set(&mut out, CQ_TC);
    local_get(&mut out, CQ_AX);
    local_set(&mut out, CQ_MA);
    out.push(ELSE);
    local_get(&mut out, CQ_AY);
    local_get(&mut out, CQ_AZ);
    out.push(F32_GE);
    out.push(IF);
    out.push(0x40);
    local_get(&mut out, CQ_RY);
    f32_const(&mut out, 0.0);
    out.push(F32_GE);
    out.push(IF);
    out.push(0x40);
    i32_const(&mut out, 2);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RZ);
    local_set(&mut out, CQ_TC);
    out.push(ELSE);
    i32_const(&mut out, 3);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RZ);
    out.push(F32_NEG);
    local_set(&mut out, CQ_TC);
    out.push(END);
    local_get(&mut out, CQ_RX);
    local_set(&mut out, CQ_SC);
    local_get(&mut out, CQ_AY);
    local_set(&mut out, CQ_MA);
    out.push(ELSE);
    local_get(&mut out, CQ_RZ);
    f32_const(&mut out, 0.0);
    out.push(F32_GE);
    out.push(IF);
    out.push(0x40);
    i32_const(&mut out, 4);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RX);
    local_set(&mut out, CQ_SC);
    out.push(ELSE);
    i32_const(&mut out, 5);
    local_set(&mut out, CQ_FACE);
    local_get(&mut out, CQ_RX);
    out.push(F32_NEG);
    local_set(&mut out, CQ_SC);
    out.push(END);
    local_get(&mut out, CQ_RY);
    out.push(F32_NEG);
    local_set(&mut out, CQ_TC);
    local_get(&mut out, CQ_AZ);
    local_set(&mut out, CQ_MA);
    out.push(END);
    out.push(END);
    // Guard zero, tiny and non-finite major axes to face 0 at the face centre.
    local_get(&mut out, CQ_MA);
    f32_const(&mut out, 1e-30);
    out.push(F32_GE);
    local_get(&mut out, CQ_MA);
    local_get(&mut out, CQ_MA);
    out.push(F32_SUB);
    f32_const(&mut out, 0.0);
    out.push(F32_EQ);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    f32_const(&mut out, 0.5);
    local_get(&mut out, CQ_MA);
    out.push(F32_DIV);
    local_set(&mut out, CQ_TMP);
    local_get(&mut out, CQ_SC);
    local_get(&mut out, CQ_TMP);
    out.push(F32_MUL);
    f32_const(&mut out, 0.5);
    out.push(F32_ADD);
    local_set(&mut out, CQ_SC);
    local_get(&mut out, CQ_TC);
    local_get(&mut out, CQ_TMP);
    out.push(F32_MUL);
    f32_const(&mut out, 0.5);
    out.push(F32_ADD);
    local_set(&mut out, CQ_TC);
    out.push(ELSE);
    i32_const(&mut out, 0);
    local_set(&mut out, CQ_FACE);
    f32_const(&mut out, 0.5);
    local_set(&mut out, CQ_SC);
    f32_const(&mut out, 0.5);
    local_set(&mut out, CQ_TC);
    out.push(END);
    // Level descriptor: faces[face][lvl] at desc + (face * 10 + lvl) * 16.
    local_get(&mut out, CQ_DESC);
    local_get(&mut out, CQ_FACE);
    i32_const(&mut out, GALE_MAX_CUBE_LEVELS as u32);
    out.push(I32_MUL);
    local_get(&mut out, CQ_LVL);
    out.push(I32_ADD);
    i32_const(&mut out, GALE_CUBE_LEVEL_BYTES);
    out.push(I32_MUL);
    out.push(I32_ADD);
    local_set(&mut out, CQ_LEVEL);
    i32_load_from(&mut out, CQ_LEVEL, 2, 0);
    local_set(&mut out, CQ_PTR);
    i32_load_from(&mut out, CQ_LEVEL, 2, 4);
    local_set(&mut out, CQ_SIZE);
    i32_load_from(&mut out, CQ_LEVEL, 2, 8);
    local_set(&mut out, CQ_STRIDE);
    i32_load_from(&mut out, CQ_LEVEL, 2, 12);
    local_set(&mut out, CQ_LFLAGS);
    // fx = s * size - 0.5, fy = t * size - 0.5; clamp tap bases into [0, size].
    local_get(&mut out, CQ_SIZE);
    out.push(F32_CONVERT_I32_S);
    local_set(&mut out, CQ_TMP);
    local_get(&mut out, CQ_SC);
    local_get(&mut out, CQ_TMP);
    out.push(F32_MUL);
    f32_const(&mut out, 0.5);
    out.push(F32_SUB);
    local_set(&mut out, CQ_SC);
    local_get(&mut out, CQ_SC);
    out.push(F32_FLOOR);
    local_set(&mut out, CQ_D1);
    local_get(&mut out, CQ_SC);
    local_get(&mut out, CQ_D1);
    out.push(F32_SUB);
    local_set(&mut out, CQ_A);
    local_get(&mut out, CQ_D1);
    emit_trunc_sat_f32_s(&mut out);
    i32_const(&mut out, 1);
    out.push(I32_ADD);
    local_set(&mut out, CQ_BX);
    emit_clamp_cube_tap(&mut out, CQ_BX);
    local_get(&mut out, CQ_TC);
    local_get(&mut out, CQ_TMP);
    out.push(F32_MUL);
    f32_const(&mut out, 0.5);
    out.push(F32_SUB);
    local_set(&mut out, CQ_TC);
    local_get(&mut out, CQ_TC);
    out.push(F32_FLOOR);
    local_set(&mut out, CQ_D2);
    local_get(&mut out, CQ_TC);
    local_get(&mut out, CQ_D2);
    out.push(F32_SUB);
    local_set(&mut out, CQ_B);
    local_get(&mut out, CQ_D2);
    emit_trunc_sat_f32_s(&mut out);
    i32_const(&mut out, 1);
    out.push(I32_ADD);
    local_set(&mut out, CQ_BY);
    emit_clamp_cube_tap(&mut out, CQ_BY);
    // idx00 = by * stride + bx; taps are idx00, +1, +stride, +stride + 1.
    local_get(&mut out, CQ_BY);
    local_get(&mut out, CQ_STRIDE);
    out.push(I32_MUL);
    local_get(&mut out, CQ_BX);
    out.push(I32_ADD);
    local_set(&mut out, CQ_IDX);
    local_get(&mut out, CQ_LFLAGS);
    i32_const(&mut out, GALE_CUBE_LEVEL_RGB565);
    out.push(I32_AND);
    out.push(IF);
    out.push(0x40);
    for (dx, dy, word) in [
        (false, false, CQ_W0),
        (true, false, CQ_W1),
        (false, true, CQ_W2),
        (true, true, CQ_W3),
    ] {
        emit_cube_tap_word(&mut out, dx, dy, I32_LOAD16_U, 1, 1);
        emit_expand565_word(&mut out, word, CQ_TEMP);
    }
    out.push(ELSE);
    for (dx, dy, word) in [
        (false, false, CQ_W0),
        (true, false, CQ_W1),
        (false, true, CQ_W2),
        (true, true, CQ_W3),
    ] {
        emit_cube_tap_word(&mut out, dx, dy, I32_LOAD, 0, 2);
        local_set(&mut out, word);
    }
    out.push(END);
    // Unpack the four tap words into one RGBA f32x4 each and blend in float.
    for (word, dst) in [
        (CQ_W0, HV_C00),
        (CQ_W1, HV_C10),
        (CQ_W2, HV_C01),
        (CQ_W3, HV_C11),
    ] {
        local_get(&mut out, word);
        simd(&mut out, I32X4_SPLAT);
        simd(&mut out, I16X8_EXTEND_LOW_U8X16_U);
        simd(&mut out, I32X4_EXTEND_LOW_U16X8_U);
        simd(&mut out, F32X4_CONVERT_I32X4_S);
        local_set(&mut out, dst);
    }
    // top = madd(c10 - c00, a, c00); bot = madd(c11 - c01, a, c01).
    local_get(&mut out, HV_C10);
    local_get(&mut out, HV_C00);
    simd(&mut out, F32X4_SUB);
    local_get(&mut out, CQ_A);
    simd(&mut out, F32X4_SPLAT);
    local_get(&mut out, HV_C00);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, HV_A);
    local_get(&mut out, HV_C11);
    local_get(&mut out, HV_C01);
    simd(&mut out, F32X4_SUB);
    local_get(&mut out, CQ_A);
    simd(&mut out, F32X4_SPLAT);
    local_get(&mut out, HV_C01);
    simd(&mut out, F32X4_RELAXED_MADD);
    local_set(&mut out, HV_B);
    // res = madd(bot - top, b, top) * (1 / 255).
    local_get(&mut out, HV_B);
    local_get(&mut out, HV_A);
    simd(&mut out, F32X4_SUB);
    local_get(&mut out, CQ_B);
    simd(&mut out, F32X4_SPLAT);
    local_get(&mut out, HV_A);
    simd(&mut out, F32X4_RELAXED_MADD);
    splat_f32_val(&mut out, INV_255);
    simd(&mut out, F32X4_MUL);
    local_set(&mut out, HV_RX);
    for ch in 0..4u32 {
        local_get(&mut out, CQ_ADDR);
        if ch != 0 {
            i32_const(&mut out, ch * 16);
            out.push(I32_ADD);
        }
        local_get(&mut out, HV_RX);
        simd(&mut out, F32X4_EXTRACT_LANE);
        out.push(ch as u8);
        out.push(F32_STORE);
        memarg(&mut out, 2, 0);
    }
    // Next lane.
    local_get(&mut out, CQ_LANE);
    i32_const(&mut out, 1);
    out.push(I32_ADD);
    local_set(&mut out, CQ_LANE);
    local_get(&mut out, CQ_LANE);
    i32_const(&mut out, 4);
    out.push(I32_LT_S);
    out.push(BR_IF);
    out.push(0);
    out.push(END);
    // Cross-face results were staged as RGBA channel planes at `scratch_ptr`.
    for (offset, dst) in [(0u32, HO_R), (16, HO_G), (32, HO_B), (48, HO_A)] {
        load_v128(&mut out, CQ_OUT, offset);
        local_set(&mut out, dst);
    }
    out.push(END);
    push_quad_results(&mut out);
    out.push(END);
    out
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

    const FS_DERIV: &str = r#"
#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(dFdx(v_color.rgb), 1.0); }
"#;

    const FS_POW: &str = r#"
precision highp float;
varying vec4 v_color;
void main() { gl_FragColor = vec4(pow(v_color.rgb, vec3(2.2)), 1.0); }
"#;

    const FS_POW_CONST_BASE: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
  gl_FragColor = vec4(pow(2.718281828459045, v_color.r), 1.0, 1.0, 1.0);
}
"#;

    const AQ_VS: &str = r#"
attribute vec4 a_position;
attribute vec3 a_normal;
attribute vec2 a_texCoord;
attribute vec3 a_tangent;
attribute vec3 a_binormal;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_tangent;
varying vec3 v_binormal;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
void main() {
  v_texCoord = a_texCoord;
  v_position = a_position;
  v_normal = a_normal;
  v_tangent = a_tangent;
  v_binormal = a_binormal;
  v_surfaceToLight = a_normal;
  v_surfaceToView = a_tangent;
  gl_Position = v_position;
}
"#;

    const AQ_FS_DIFFUSE: &str = r#"
precision highp float;
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
// #fogUniforms
vec4 lit(float l, float h, float m) {
  return vec4(1.0, max(l, 0.0), (l > 0.0) ? pow(max(0.0, h), m) : 0.0, 1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight), dot(normal, halfVector), shininess);
  vec4 outColor = vec4((lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
    specular * litR.z * specularFactor)).rgb, diffuseColor.a);
  // #fogCode
  gl_FragColor = outColor;
}
"#;

    const AQ_FS_NORMAL_MAP: &str = r#"
precision highp float;
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_tangent;
varying vec3 v_binormal;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform sampler2D normalMap;
uniform float shininess;
uniform float specularFactor;
// #fogUniforms
vec4 lit(float l, float h, float m) {
  return vec4(1.0, max(l, 0.0), (l > 0.0) ? pow(max(0.0, h), m) : 0.0, 1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  mat3 tangentToWorld = mat3(v_tangent, v_binormal, v_normal);
  vec4 normalSpec = texture2D(normalMap, v_texCoord.xy);
  vec3 tangentNormal = normalSpec.xyz - vec3(0.5, 0.5, 0.5);
  vec3 normal = tangentToWorld * tangentNormal;
  normal = normalize(normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight), dot(normal, halfVector), shininess);
  vec4 outColor = vec4((lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
    specular * litR.z * specularFactor * normalSpec.a)).rgb, diffuseColor.a);
  // #fogCode
  gl_FragColor = outColor;
}
"#;

    const AQ_FS_FISH_REFLECTION: &str = r#"
precision highp float;
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_tangent;
varying vec3 v_binormal;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform sampler2D normalMap;
uniform sampler2D reflectionMap;
uniform samplerCube skybox;
uniform float shininess;
uniform float specularFactor;
// #fogUniforms
vec4 lit(float l, float h, float m) {
  return vec4(1.0, max(l, 0.0), (l > 0.0) ? pow(max(0.0, h), m) : 0.0, 1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  mat3 tangentToWorld = mat3(v_tangent, v_binormal, v_normal);
  vec4 normalSpec = texture2D(normalMap, v_texCoord.xy);
  vec4 reflection = texture2D(reflectionMap, v_texCoord.xy);
  vec3 tangentNormal = normalSpec.xyz - vec3(0.5, 0.5, 0.5);
  vec3 normal = tangentToWorld * tangentNormal;
  normal = normalize(normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec4 skyColor = textureCube(skybox, -reflect(surfaceToView, normal));
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight), dot(normal, halfVector), shininess);
  vec4 outColor = vec4(mix(skyColor, lightColor * (diffuseColor * litR.y +
    diffuseColor * ambient + specular * litR.z * specularFactor * normalSpec.a),
    1.0 - reflection.r).rgb, diffuseColor.a);
  // #fogCode
  gl_FragColor = outColor;
}
"#;

    const AQ_FS_OUTER_REFRACTION: &str = r#"
precision highp float;
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_tangent;
varying vec3 v_binormal;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform sampler2D normalMap;
uniform sampler2D reflectionMap;
uniform samplerCube skybox;
uniform float shininess;
uniform float specularFactor;
// #fogUniforms
vec4 lit(float l, float h, float m) {
  return vec4(1.0, max(l, 0.0), (l > 0.0) ? pow(max(0.0, h), m) : 0.0, 1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  mat3 tangentToWorld = mat3(v_tangent, v_binormal, v_normal);
  vec4 normalSpec = texture2D(normalMap, v_texCoord.xy);
  vec4 reflection = texture2D(reflectionMap, v_texCoord.xy);
  vec3 tangentNormal = normalSpec.xyz - vec3(0.5, 0.5, 0.5);
  vec3 normal = tangentToWorld * tangentNormal;
  normal = normalize(normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec4 skyColor = textureCube(skybox, -reflect(surfaceToView, normal));
  float fudgeAmount = 1.1;
  vec3 fudge = skyColor.rgb * vec3(fudgeAmount, fudgeAmount, fudgeAmount);
  float bright = min(1.0, fudge.r * fudge.g * fudge.b);
  vec4 reflectColor = mix(vec4(skyColor.rgb, bright), diffuseColor, 1.0 - reflection.r);
  float r = abs(dot(surfaceToView, normal));
  vec4 outColor = vec4(mix(skyColor, reflectColor, (r + 0.3) * reflection.r).rgb, 1.0 - r);
  // #fogCode
  gl_FragColor = outColor;
}
"#;

    const AQ_FS_SEAWEED: &str = r#"
precision highp float;
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_tangent;
varying vec3 v_binormal;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
// #fogUniforms
vec4 lit(float l, float h, float m) {
  return vec4(1.0, max(l, 0.0), (l > 0.0) ? pow(max(0.0, h), m) : 0.0, 1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  if (diffuseColor.a < 0.5) {
    discard;
  }
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight), dot(normal, halfVector), shininess);
  vec4 outColor = vec4((lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
    specular * litR.z * specularFactor)).rgb, diffuseColor.a);
  // #fogCode
  gl_FragColor = outColor;
}
"#;

    const AQ_FOG_UNIFORMS: &str = "uniform float fogPower;\nuniform float fogMult;\n\
        uniform float fogOffset;\nuniform vec4 fogColor;";
    const AQ_FOG_CODE: &str = "outColor = mix(outColor, vec4(fogColor.rgb, diffuseColor.a), \
        clamp(pow((v_position.z / v_position.w), fogPower) * fogMult - fogOffset, 0.0, 1.0));";

    fn with_aquarium_fog(fs: &str) -> String {
        fs.replace("// #fogUniforms", AQ_FOG_UNIFORMS)
            .replace("// #fogCode", AQ_FOG_CODE)
    }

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
    fn returns_none_for_derivatives_or_unsupported_shader() {
        assert!(emit_frag_wasm(&compile(VS_VARY, FS_DERIV)).is_none());
    }

    #[test]
    fn emits_wasm_with_discard_mask_for_discard_shader() {
        let prog = compile(VS_VARY, FS_DISCARD);
        let emitted = emit_frag_wasm(&prog).expect("discard tape emits wasm");
        assert!(emitted.has_discard);
        assert!(!emitted.uses_aux);
        assert_eq!(&emitted.wasm_bytes[..4], b"\0asm");
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
        let again = emit_frag_wasm(&prog).expect("second emit succeeds");
        assert_eq!(again.wasm_bytes, emitted.wasm_bytes);
    }

    #[test]
    fn emits_aquarium_seaweed_discard_shader() {
        let source = with_aquarium_fog(AQ_FS_SEAWEED);
        let prog = compile(AQ_VS, &source);
        let emitted = emit_frag_wasm(&prog).expect("seaweed discard shader emits wasm");
        assert!(emitted.has_discard);
        assert_eq!(&emitted.wasm_bytes[..4], b"\0asm");
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
        let kernel = recognize_opts(&prog, true, true).expect("recognized kernel");
        let tape = kernel.micro_tape().expect("micro tape");
        assert!(tape.has_discard());
    }

    #[test]
    fn inlines_pow_for_power_shader() {
        let emitted = emit_frag_wasm(&compile(VS_VARY, FS_POW)).expect("pow tape emits wasm");
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
        assert!(!contains(&emitted.wasm_bytes, b"webgl_gale_pow_16"));
    }

    #[test]
    fn pow_const_base_emits_exp2_helper_without_pow() {
        let prog = compile(VS_VARY, FS_POW_CONST_BASE);
        let kernel = recognize_opts(&prog, true, true).expect("recognized kernel");
        let tape = kernel.micro_tape().expect("micro tape");
        let ops = tape.ops();
        assert!(
            ops.iter()
                .any(|op| op.kind() & 0x1f == K_POW && op.kind() & 0x80 == 0),
            "shader must keep an unfused K_POW"
        );
        let hosts = HostFns::for_tape(tape);
        assert!(hosts.exp2_v128.is_some(), "constant base uses exp2_v128");
        assert!(hosts.pow_v128.is_none(), "constant base skips pow_v128");
        let emitted = emit_frag_wasm(&prog).expect("constant-base pow tape emits wasm");
        assert_eq!(&emitted.wasm_bytes[..4], b"\0asm");
        assert!(contains(&emitted.wasm_bytes, b"shade_batch"));
        assert!(contains(&emitted.wasm_bytes, &emit_exp2_body()));
        assert!(!contains(&emitted.wasm_bytes, &emit_pow_body()));
        let again = emit_frag_wasm(&prog).expect("second emit succeeds");
        assert_eq!(again.wasm_bytes, emitted.wasm_bytes);
    }

    #[test]
    fn emits_aquarium_fish_and_dome_shaders() {
        let cases = [
            ("diffuse", AQ_FS_DIFFUSE, false),
            ("normalMap", AQ_FS_NORMAL_MAP, false),
            ("fishReflection", AQ_FS_FISH_REFLECTION, true),
            ("outerRefraction", AQ_FS_OUTER_REFRACTION, true),
        ];
        for (name, fs, cube) in cases {
            let source = with_aquarium_fog(fs);
            let prog = compile(AQ_VS, &source);
            let emitted = emit_frag_wasm(&prog)
                .unwrap_or_else(|| panic!("{name} fragment shader must emit wasm"));
            assert!(
                !contains(&emitted.wasm_bytes, b"webgl_gale_pow_16"),
                "{name} inlines pow"
            );
            assert_eq!(
                contains(&emitted.wasm_bytes, b"webgl_gale_sample_cube_16"),
                cube,
                "{name} cube import"
            );
            assert!(
                emitted.wasm_bytes.len() < 18_000,
                "{name} emitted {} bytes, expected compact wasm",
                emitted.wasm_bytes.len()
            );
            let kernel = recognize_opts(&prog, true, true).expect("recognized kernel");
            let tape = kernel.micro_tape().expect("micro tape");
            let plan = plan_temp_slots(tape, HostFns::for_tape(tape)).expect("temp plan");
            assert!(
                plan.phys_slots <= usize::from(tape.num_temps()),
                "{name} physical slots {} exceed tape temps {}",
                plan.phys_slots,
                tape.num_temps()
            );
        }
    }

    fn flag_branch_prefix(flag: u32) -> Vec<u8> {
        let mut p = Vec::new();
        local_get(&mut p, HL_FLAGS);
        i32_const(&mut p, flag);
        p.push(I32_AND);
        p.push(IF);
        p.push(0x40);
        p
    }

    fn nearest_tap_prefix(coord: u32, mask: u32, tap: u32, bound: u32, flag: u32) -> Vec<u8> {
        let mut p = Vec::new();
        local_get(&mut p, coord);
        local_get(&mut p, mask);
        i32_const(&mut p, 1);
        p.push(I32_ADD);
        p.push(F32_CONVERT_I32_S);
        simd(&mut p, F32X4_SPLAT);
        simd(&mut p, F32X4_MUL);
        simd(&mut p, F32X4_FLOOR);
        simd(&mut p, I32X4_TRUNC_SAT_F32X4_S);
        local_set(&mut p, tap);
        local_get(&mut p, mask);
        simd(&mut p, I32X4_SPLAT);
        local_set(&mut p, bound);
        local_get(&mut p, HL_FLAGS);
        i32_const(&mut p, flag);
        p.push(I32_AND);
        p.push(IF);
        p.push(0x40);
        local_get(&mut p, tap);
        local_get(&mut p, bound);
        simd(&mut p, V128_AND);
        local_set(&mut p, tap);
        p.push(ELSE);
        local_get(&mut p, tap);
        splat_i32(&mut p, 0);
        simd(&mut p, I32X4_MAX_S);
        local_get(&mut p, bound);
        simd(&mut p, I32X4_MIN_S);
        local_set(&mut p, tap);
        p.push(END);
        p
    }

    #[test]
    fn sample2d_helper_emits_nearest_and_y_flip_paths() {
        let body = emit_sample2d_pot_body();
        let mut flip = flag_branch_prefix(GALE_TEX2D_FLAG_Y_FLIP);
        splat_f32_val(&mut flip, 1.0);
        local_get(&mut flip, HU_V);
        simd(&mut flip, F32X4_SUB);
        local_set(&mut flip, HU_V);
        flip.push(END);
        assert!(
            contains(&body, &flip),
            "y flip rewrites v in the shared prefix"
        );
        assert!(
            contains(&body, &flag_branch_prefix(GALE_TEX2D_FLAG_NEAREST)),
            "nearest branch guards on the flag"
        );
        for (coord, mask, tap, bound, flag) in [
            (HU_U, HL_WMASK, HV_X0, HV_WM, GALE_TEX2D_FLAG_X_REPEAT),
            (HU_V, HL_HMASK, HV_Y0, HV_HM, GALE_TEX2D_FLAG_Y_REPEAT),
        ] {
            assert!(
                contains(&body, &nearest_tap_prefix(coord, mask, tap, bound, flag)),
                "nearest tap prefix for coord {coord}"
            );
        }
        for (load, align) in [(I32_LOAD16_U, 1), (I32_LOAD, 0)] {
            let mut gather = Vec::new();
            emit_gather(&mut gather, HV_ADDR0, HV_C00, load, align);
            assert!(
                contains(&body, &gather),
                "nearest gathers one texel per lane"
            );
        }
    }

    #[test]
    fn textured_module_embeds_nearest_and_y_flip_branches() {
        let prog = compile(VS_UV, FS_SAMPLE);
        let emitted = emit_frag_wasm(&prog).expect("textured tape emits wasm");
        assert_eq!(&emitted.wasm_bytes[..4], b"\0asm");
        assert!(contains(
            &emitted.wasm_bytes,
            &flag_branch_prefix(GALE_TEX2D_FLAG_Y_FLIP)
        ));
        assert!(contains(
            &emitted.wasm_bytes,
            &flag_branch_prefix(GALE_TEX2D_FLAG_NEAREST)
        ));
        let again = emit_frag_wasm(&prog).expect("second emit succeeds");
        assert_eq!(again.wasm_bytes, emitted.wasm_bytes);
    }
}
