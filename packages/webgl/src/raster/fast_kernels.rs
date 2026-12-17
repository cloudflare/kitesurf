// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! IR-matched native fragment kernels. The rasterizer recognizes a whole fragment
//! program once per draw and evaluates it with SIMD lanes, so the hot tile loops run
//! no `ShaderVm` dispatch and no register-file load/store. Recognition is
//! conservative: any op outside a supported shape returns `None` and the VM runs.

use crate::math::{Lane4, Lane16};
use crate::shader::ir::TextureSampler;

use self::eval::{eval_tape, eval_tape_owned};
use self::specialized::{apply_color_mod_in_place, eval_normal_mapped_tex2d};

mod compile;
mod eval;
mod ops;
mod recognize;
pub(crate) mod separable;
mod specialized;
#[cfg(test)]
mod tests;

pub(crate) use self::recognize::{recognize, recognize_opts};

/// Fragment builtins and derivative scale for a tape that reads screen-space ops.
#[derive(Clone, Copy)]
pub(crate) struct TapeAux<'a> {
    /// `gl_FragCoord.x` per quad, matching the batch layout.
    pub frag_x: &'a [Lane4; 4],
    /// `gl_FragCoord.y` per quad, matching the batch layout.
    pub frag_y: &'a [Lane4; 4],
    /// Multiplier applied to `dFdx`/`dFdy`/`fwidth`; `0.5` on coarse super-quads.
    pub deriv_scale: f32,
}

/// Where a textured kernel's modulation color comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColorMod {
    /// No modulation: the sample is written unchanged.
    None,
    /// A literal `vec4`.
    Constant([f32; 4]),
    /// A `vec4` uniform starting at `offset`.
    Uniform { offset: u16 },
    /// A `vec4` interpolated varying starting at `slot`.
    Varying { slot: u16 },
    /// The sampled RGB with a literal alpha, as `vec4(texture2D(..).rgb, a)` writes.
    SampleRgbConstAlpha(f32),
    /// `sample * scale + bias`, per channel; `fused` when the IR used one `MulAdd`.
    Affine {
        scale: [Leaf; 4],
        bias: [Leaf; 4],
        fused: bool,
    },
}

/// A fragment program the rasterizer can evaluate without the VM.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NativeFragKernel {
    /// Writes depth only: every color output is masked off.
    DepthOnly,
    /// Writes an interpolated 3- or 4-component varying; `alpha_const` fills a vec3 alpha.
    VaryingColor {
        slot: u16,
        has_alpha: bool,
        alpha_const: f32,
    },
    /// Writes `texture2D(sampler, v_uv)`, optionally multiplied by `color`.
    TexturedModulated {
        uv_slot: u16,
        sampler: u8,
        color: ColorMod,
    },
    /// Samples a 2D texture at `normalize(v_normal).xy * uv_scale + uv_bias`. When `outs`
    /// has a spare row, that row holds the resolved UVs instead of the shadow stack.
    NormalMappedTex2D {
        normal_slot: u16,
        uv_scale: [f32; 2],
        uv_bias: [f32; 2],
        neg: [bool; 2],
        fused: bool,
        sampler: u8,
        color: ColorMod,
    },
    /// Runs a recognized straight-line body as native SIMD micro-ops.
    Micro(MicroTape),
}

impl NativeFragKernel {
    /// True for a kernel that writes color, so the flush must pack `outs[0]`.
    pub(crate) fn writes_color(self) -> bool {
        !matches!(self, Self::DepthOnly)
    }

    /// True when a micro tape reads fragment builtins or screen-space derivatives.
    pub(crate) fn needs_aux(&self) -> bool {
        matches!(self, Self::Micro(tape) if tape.uses_aux())
    }

    /// Evaluates the kernel for one 16-lane batch into `outs[0]`. `inputs` are the
    /// interpolated varying registers the VM would load. Returns false when a slot
    /// the kernel needs is missing, so the caller can fall back to the VM.
    pub(crate) fn eval_color(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        active: Lane16,
        outs: &mut [[Lane16; 4]],
        tape_regs: &mut [Lane16; 32],
    ) -> bool {
        match self {
            Self::DepthOnly => true,
            Self::VaryingColor {
                slot,
                has_alpha,
                alpha_const,
            } => {
                let s = *slot as usize;
                // A `varying vec3` allocates three scalar slots; only the alpha form needs four.
                let need = if *has_alpha { 4 } else { 3 };
                let Some(src) = inputs.get(s..s + need) else {
                    return false;
                };
                let (Some(&c0), Some(&c1), Some(&c2)) = (src.first(), src.get(1), src.get(2))
                else {
                    return false;
                };
                let alpha = if *has_alpha {
                    let Some(&a) = src.get(3) else { return false };
                    a
                } else {
                    Lane16::splat_f32(*alpha_const)
                };
                let Some(out) = outs.first_mut() else {
                    return false;
                };
                out[0] = c0;
                out[1] = c1;
                out[2] = c2;
                out[3] = alpha;
                true
            }
            Self::TexturedModulated {
                uv_slot,
                sampler,
                color,
            } => {
                let s = *uv_slot as usize;
                let Some(uv) = inputs
                    .get(s..s + 2)
                    .and_then(|v| <&[Lane16; 2]>::try_from(v).ok())
                else {
                    return false;
                };
                let Some(out) = outs.first_mut() else {
                    return false;
                };
                samplers.sample_2d_16(*sampler, &uv[0], &uv[1], &active, out);
                apply_color_mod_in_place(color, inputs, uniforms, out)
            }
            Self::NormalMappedTex2D { .. } => {
                eval_normal_mapped_tex2d(inputs, uniforms, samplers, self, &active, outs)
            }
            Self::Micro(tape) => {
                // A discard tape needs `eval_color_discard`; falling back keeps discards exact.
                if tape.has_discard() {
                    return false;
                }
                eval_tape(
                    tape, inputs, uniforms, samplers, &active, outs, None, tape_regs, None,
                )
            }
        }
    }

    /// Evaluates a micro tape with fragment builtins and derivative scale.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn eval_color_ctx(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        active: Lane16,
        outs: &mut [[Lane16; 4]],
        tape_regs: &mut [Lane16; 32],
        aux: Option<&TapeAux<'_>>,
    ) -> bool {
        match self {
            Self::Micro(tape) => {
                if tape.has_discard() {
                    return false;
                }
                eval_tape(
                    tape, inputs, uniforms, samplers, &active, outs, None, tape_regs, aux,
                )
            }
            _ => self.eval_color(inputs, uniforms, samplers, active, outs, tape_regs),
        }
    }

    /// True when the kernel retires lanes through a tape discard op.
    #[allow(dead_code)]
    pub(crate) fn uses_discard(&self) -> bool {
        matches!(self, Self::Micro(tape) if tape.has_discard())
    }

    /// Evaluates the kernel and reports the active lanes retired by `discard` in `discard_mask`,
    /// where bit `lane` is set for each active lane the shader discards.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn eval_color_discard(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        active: Lane16,
        outs: &mut [[Lane16; 4]],
        discard_mask: &mut u16,
        tape_regs: &mut [Lane16; 32],
    ) -> bool {
        self.eval_color_discard_ctx(
            inputs,
            uniforms,
            samplers,
            active,
            outs,
            discard_mask,
            tape_regs,
            None,
        )
    }

    /// Discard evaluation with fragment builtins and derivative scale, matching the VM's
    /// `gl_FragCoord.xy` inputs bit for bit.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn eval_color_discard_ctx(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        active: Lane16,
        outs: &mut [[Lane16; 4]],
        discard_mask: &mut u16,
        tape_regs: &mut [Lane16; 32],
        aux: Option<&TapeAux<'_>>,
    ) -> bool {
        *discard_mask = 0;
        match self {
            Self::Micro(tape) => {
                if aux.is_none() && tape.uses_aux() {
                    return false;
                }
                eval_tape_owned(
                    tape,
                    inputs,
                    uniforms,
                    samplers,
                    active,
                    outs,
                    Some(discard_mask),
                    tape_regs,
                    aux,
                )
            }
            _ => self.eval_color(inputs, uniforms, samplers, active, outs, tape_regs),
        }
    }
}

/// A leaf source a kernel can splat: an interpolated varying, a literal, or a uniform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Leaf {
    Input(u16),
    Const(u32),
    Uniform(u16),
}

/// Operand source kinds, stored in the top two bits of an operand byte.
const SRC_TEMP: u8 = 0;
const SRC_INPUT: u8 = 1;
const SRC_UNIFORM: u8 = 2;
const SRC_CONST: u8 = 3;

/// Tape temporary count; operand indices mask with it so no bounds check runs.
const MAX_TEMPS: usize = 32;
/// Fixed 32-lane temporary file shared by every tape kernel.
type TapeRegs = [Lane16; MAX_TEMPS];
/// Longest tape a kernel stores; covers the 23-tap UnrealBloom Gaussian blur.
const MAX_TAPE_OPS: usize = 109;
/// Most texture samples a tape may carry; covers the 23-tap UnrealBloom Gaussian blur.
const MAX_TAPE_SAMPLES: u8 = 24;
/// Largest window of literal constants a tape can address. Power of two so the operand
/// decoder masks a six-bit constant slot with `MAX_TAPE_CONSTS - 1`.
const MAX_TAPE_CONSTS: usize = 32;
/// Most outlined ops an unfused ALU tape may carry before the VM's packed path is faster;
/// keeps heavy vector shaders like MSDF UI on `fast_op::run`. Sample tapes are exempt.
const MAX_WIDE_UNFUSED_OPS: usize = 48;
/// Live setup ops are rejected once they reach this share of body ops (1/5) on a body of at
/// least `MIN_SETUP_BODY_OPS` ops and at least `MIN_LIVE_SETUP_OPS` ops; the VM runs setup
/// once per draw instead of every batch, while small tapes still beat VM dispatch.
const SETUP_BODY_DIVISOR: usize = 5;
/// Minimum live setup op count before the setup-share guard applies.
const MIN_LIVE_SETUP_OPS: usize = 4;
/// Minimum body op count before the setup-share guard applies.
const MIN_SETUP_BODY_OPS: usize = 16;
/// Distinct scalar UV offsets a shifted sample op can reference.
const MAX_UV_DELTAS: usize = 8;
/// Delta table byte reserved for coordinates with no UV offset; no real operand encodes it.
const ZERO_DELTA_BYTE: u8 = u8::MAX;
/// `RawOp::imm` bit marking a fused sample op that carries UV offsets or uses the UV path.
const UV_PATH_BIT: u8 = 1 << 5;
/// `MicroTape::flags` bits.
const FLAG_NEEDS_SCRATCH: u8 = 1;
const FLAG_HAS_FUSED: u8 = 2;
const FLAG_USES_AUX: u8 = 4;
/// True when the tape carries at least two 2D sample ops, so caching one resolved
/// `Fast2DUnit` amortizes its lookup across taps.
const FLAG_MULTI_SAMPLE: u8 = 8;

const K_MOV: u8 = 0;
const K_NEG: u8 = 1;
const K_ADD: u8 = 2;
const K_SUB: u8 = 3;
const K_MUL: u8 = 4;
const K_MULADD: u8 = 5;
const K_DIV: u8 = 6;
const K_MAX: u8 = 7;
const K_MIN: u8 = 8;
const K_CMP: u8 = 9;
const K_SELECT: u8 = 10;
const K_CLAMP: u8 = 11;
const K_POW: u8 = 12;
const K_DOT3: u8 = 13;
const K_NORM3: u8 = 14;
const K_VADD: u8 = 15;
const K_VSUB: u8 = 16;
const K_VMUL: u8 = 17;
const K_VMULS: u8 = 18;
const K_VFMADD: u8 = 19;
const K_VFMADDS: u8 = 20;
const K_SAMPLE2D: u8 = 21;
const K_AND: u8 = 22;
const K_DISCARD_IF: u8 = 23;
const K_DISCARD_CMP: u8 = 24;
const K_SQRT: u8 = 25;
const K_RSQRT: u8 = 26;
/// Loads a contiguous input, uniform or literal run into temporaries.
const K_LOAD: u8 = 27;
/// Samples 2D and multiplies the sampled channels by a scalar weight.
const K_SAMPLE2D_MULS: u8 = 28;
/// Samples 2D and accumulates `sample * weight` into the destination run in place.
const K_SAMPLE2D_MADD: u8 = 29;
/// Adds or subtracts two 3-lane runs and normalizes the result; `c` holds the sub flag.
const K_NORM3_BIN: u8 = 30;
/// Computes a 3-component dot product and takes its maximum with a scalar operand.
const K_DOT3_MAX: u8 = 31;
/// Extension ops share `K_DOT3_MAX`'s low five bits and set bit 7; `c` selects the op.
const K_EXT: u8 = 0x80 | K_DOT3_MAX;
/// `K_EXT` discriminators stored in the encoded `c` byte.
const EXT_SIN: u8 = 0;
const EXT_DFDX: u8 = 1;
const EXT_DFDY: u8 = 2;
const EXT_FWIDTH: u8 = 3;
const EXT_FRAG_X: u8 = 4;
const EXT_FRAG_Y: u8 = 5;
const EXT_VADDS: u8 = 6;
const EXT_VSUBS: u8 = 7;
const EXT_VSUBR: u8 = 8;
const EXT_COS: u8 = 9;
const EXT_ABS: u8 = 10;
const EXT_MUL_SIN: u8 = 11;
const EXT_MUL_COS: u8 = 12;
const EXT_FLOOR: u8 = 13;
const EXT_FRACT: u8 = 14;
const EXT_EXP: u8 = 15;
const EXT_EXP2: u8 = 16;
const EXT_LOG: u8 = 17;
const EXT_LOG2: u8 = 18;
const EXT_VNEG: u8 = 19;
const EXT_VABS: u8 = 20;
const EXT_VSQRT: u8 = 21;
const EXT_VFLOOR: u8 = 22;
const EXT_VFRACT: u8 = 23;
const EXT_VEXP: u8 = 24;
const EXT_VEXP2: u8 = 25;
const EXT_VSIN: u8 = 26;
const EXT_VCOS: u8 = 27;
const EXT_VMAXS: u8 = 28;
const EXT_VMINS: u8 = 29;
const EXT_VDIVS: u8 = 30;
const EXT_VSTEPS: u8 = 31;
const EXT_VSTEPR: u8 = 32;
const EXT_VDIVR: u8 = 33;
const EXT_REFLECT3: u8 = 34;
const EXT_SINCOS: u8 = 35;
const EXT_SAMPLE2D_LOD: u8 = 36;
const EXT_SAMPLE_CUBE: u8 = 37;
const EXT_SAMPLE_CUBE_LOD: u8 = 38;
const EXT_SAMPLE2D_SHADOW: u8 = 39;

/// Fused micro-op kinds that reuse a base opcode with bit 7 set. Each keeps the operands
/// needed to reproduce the unfused pair or triple bit for bit.
const K_VMUL_ADD: u8 = 0x80 | K_VADD;
const K_VMUL_SUB: u8 = 0x80 | K_VSUB;
const K_VMUL_MUL: u8 = 0x80 | K_VMUL;
const K_VMUL_SUBR: u8 = 0x80 | K_VMULS;
const K_SUB_DIV_CLAMP: u8 = 0x80 | K_CLAMP;
const K_LEN2: u8 = 0x80 | K_SQRT;
const K_MULADD_SIN: u8 = 0x80 | K_MULADD;
const K_VSELECT: u8 = 0x80 | K_SELECT;
const K_VFMSUB_S: u8 = 0x80 | K_VFMADDS;
const K_SMOOTHSTEP: u8 = 0x80 | K_MUL;
const K_SMOOTHSTEP_PRE: u8 = 0x80 | K_DIV;
const K_NOT: u8 = 0x80 | K_NEG;
const K_VMIXS: u8 = 0x80 | K_POW;
const K_VCLAMPS: u8 = 0x80 | K_MIN;
/// Fuses `dot(a, b) + c` for a three-lane dot product and a scalar addend.
const K_DOT3_ADD: u8 = 0x80 | K_DOT3;
/// Fuses `step(edge, x)` into the scalar sum that accumulates it.
const K_STEP_ADD: u8 = 0x80 | K_AND;

/// One native SIMD micro-op. The packed head holds `kind` in its low byte (opcode in its low
/// five bits, `width - 1` in bits 5-6), `dst` next, then operands `a` and `b`; `c` holds the
/// fifth operand byte, or the sampler unit for `K_SAMPLE2D` and comparison for
/// `K_CMP`/`K_DISCARD_CMP`. Fused samples split their sampler slot across `kind` and `dst` bits.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(C, packed)]
pub(crate) struct MicroOp {
    head: u32,
    c: u8,
}

impl core::fmt::Debug for MicroOp {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MicroOp")
            .field("kind", &self.kind())
            .field("dst", &self.dst())
            .field("a", &self.a())
            .field("b", &self.b())
            .field("c", &self.c())
            .finish()
    }
}

impl MicroOp {
    const NONE: Self = Self { head: 0, c: 0 };

    #[inline(always)]
    fn new(kind: u8, dst: u8, a: u8, b: u8, c: u8) -> Self {
        Self {
            head: u32::from_le_bytes([kind, dst, a, b]),
            c,
        }
    }

    #[inline(always)]
    fn kind(&self) -> u8 {
        self.head as u8
    }

    #[inline(always)]
    fn dst(&self) -> u8 {
        (self.head >> 8) as u8
    }

    #[inline(always)]
    fn a(&self) -> u8 {
        (self.head >> 16) as u8
    }

    #[inline(always)]
    fn b(&self) -> u8 {
        (self.head >> 24) as u8
    }

    #[inline(always)]
    fn c(&self) -> u8 {
        self.c
    }

    /// Packs the opcode, destination and UV operands so a run scan compares one word.
    #[inline(always)]
    fn head_key(&self) -> u32 {
        self.head
    }
}

/// A whole recognized fragment body as straight-line SIMD micro-ops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MicroTape {
    ops: [MicroOp; MAX_TAPE_OPS],
    len: u8,
    consts: [f32; MAX_TAPE_CONSTS],
    /// Highest varying slot read plus one; a batch with fewer slots falls back to the VM.
    inputs: u8,
    /// Highest uniform index read plus one; a batch with fewer uniforms falls back to the VM.
    uniforms: u8,
    /// True when the ops include a lane discard.
    discard: bool,
    /// Highest temporary index written plus one, clamped to `MAX_TEMPS`.
    num_temps: u8,
    /// Packed `FLAG_*` bits: scratch reservation and fused dispatch.
    flags: u8,
    /// The four color output operands.
    out: [u8; 4],
    /// Scalar UV delta operand bytes for shifted sample ops.
    uv_deltas: [u8; MAX_UV_DELTAS],
    /// Number of entries used in `uv_deltas`.
    uv_delta_count: u8,
    /// Packed UV delta nibbles per shifted sample op: low nibble u, high nibble v.
    uv_ops: [u8; MAX_TAPE_SAMPLES as usize],
}

impl MicroTape {
    fn has_discard(&self) -> bool {
        self.discard
    }

    fn needs_scratch(&self) -> bool {
        self.flags & FLAG_NEEDS_SCRATCH != 0
    }

    fn has_fused(&self) -> bool {
        self.flags & FLAG_HAS_FUSED != 0
    }

    fn uses_aux(&self) -> bool {
        self.flags & FLAG_USES_AUX != 0
    }

    /// True when the tape has at least two 2D sample ops, so a cached `Fast2DUnit`
    /// lookup can amortize across taps instead of running once per single-tap batch.
    fn multi_sample(&self) -> bool {
        self.flags & FLAG_MULTI_SAMPLE != 0
    }
}

#[cfg(test)]
mod micro_tests {
    use super::*;
    use crate::math::{Lane16, Lane4};
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, TextureSampler};
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};
    use crate::shader::CompiledProgram;

    struct HashSampler;

    impl TextureSampler for HashSampler {
        fn sample_2d(&self, s: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            let us = u.to_f32s();
            let vs = v.to_f32s();
            let k = f32::from(s) * 0.125 + 0.25;
            let mut px = [[0.0f32; 4]; 4];
            for (l, (a, b)) in us.into_iter().zip(vs).enumerate() {
                let (x, y) = (a * 7.0 + k, b * 5.0 + k * 0.5);
                let frac = |t: f32| t - t.floor();
                px[l] = [frac(x), frac(y), frac(x * y), frac(x + y + 0.5)];
            }
            let mut out = [Lane4::zero(); 4];
            for (ch, dst) in out.iter_mut().enumerate() {
                *dst = Lane4::from_f32s(px[0][ch], px[1][ch], px[2][ch], px[3][ch]);
            }
            out
        }

        fn sample_2d_lod(&self, s: u8, u: Lane4, v: Lane4, _lod: Lane4) -> [Lane4; 4] {
            self.sample_2d(s, u, v)
        }

        fn sample_cube(&self, s: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            self.sample_2d(s, x, y.add(z))
        }

        fn texel_fetch_2d(&self, s: u8, x: Lane4, y: Lane4, _lod: Lane4) -> [Lane4; 4] {
            self.sample_2d(s, x, y)
        }

        fn texture_size_2d(&self, _slot: u8, _lod: i32) -> (f32, f32) {
            (256.0, 256.0)
        }
    }

    struct Rng(u32);

    impl Rng {
        fn next(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 >> 8) as f32 / 16_777_216.0 * 4.0 - 2.0
        }
    }

    fn compile(vs: &str, fs: &str, api: GlApi, attrs: &[(&str, u32)]) -> CompiledProgram {
        let attrs: Vec<(String, u32)> = attrs
            .iter()
            .map(|&(name, loc)| (name.to_string(), loc))
            .collect();
        compile_and_link(vs, fs, api, &attrs).expect("program links")
    }

    fn bits(v: Lane16) -> [u32; 16] {
        v.to_array().map(f32::to_bits)
    }

    fn mask_from_bits(mask: u16) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(core::array::from_fn(|l| {
                if mask & (1 << (q * 4 + l)) != 0 {
                    u32::MAX
                } else {
                    0
                }
            }))
        }))
    }

    fn uniforms_for(prog: &CompiledProgram, rng: &mut Rng) -> Vec<f32> {
        let mut u = vec![0.0f32; prog.fs_uniform_f32s as usize];
        for d in &prog.uniforms {
            let Some(off) = d.fs_offset else { continue };
            if d.ty.is_sampler() {
                continue;
            }
            let per = d.ty.scalar_count();
            let elems = d.array_len.max(1) as usize;
            let stride = if d.array_stride == 0 {
                per
            } else {
                d.array_stride as usize
            };
            for e in 0..elems {
                for k in 0..per {
                    let v = match d.name.as_str() {
                        "uRange" => 4.0 + rng.next().abs(),
                        _ => rng.next() * 0.5 + 0.5,
                    };
                    if let Some(slot) = u.get_mut(off as usize + e * stride + k) {
                        *slot = v;
                    }
                }
            }
        }
        u
    }

    fn inputs_for(prog: &CompiledProgram, rng: &mut Rng) -> Vec<Lane16> {
        (0..prog.total_varying_slots as usize)
            .map(|i| {
                let mut lanes = [0.0f32; 16];
                for (l, lane) in lanes.iter_mut().enumerate() {
                    // Every fourth lane is zero, which exercises zero-length normals.
                    *lane = if (i + l) % 4 == 0 { 0.0 } else { rng.next() };
                }
                Lane16::from_array(lanes)
            })
            .collect()
    }

    fn parity_ctx(
        prog: &CompiledProgram,
        kernel: &NativeFragKernel,
        frag_x: Lane16,
        frag_y: Lane16,
        active: Lane16,
        rng: &mut Rng,
    ) {
        let sampler = HashSampler;
        let uniforms = uniforms_for(prog, rng);
        let inputs = inputs_for(prog, rng);
        let builtins = FragmentBuiltins {
            frag_coord_x: frag_x,
            frag_coord_y: frag_y,
            frag_coord_z: Lane16::splat_f32(0.5),
            frag_coord_w: Lane16::all_ones(),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        let aux = TapeAux {
            frag_x: &frag_x.0,
            frag_y: &frag_y.0,
            deriv_scale: 1.0,
        };
        let mut vm = ShaderVm::new();
        vm.init_draw(&prog.fs, &uniforms, &sampler);
        let mut vm_out = [[Lane16::zero(); 4]; 1];
        vm.exec_fragment(
            &prog.fs,
            &uniforms,
            &sampler,
            &builtins,
            &inputs,
            active,
            &mut vm_out,
        );
        let mut native_out = [[Lane16::zero(); 4]; 1];
        let mut regs = [Lane16::zero(); 32];
        assert!(kernel.eval_color_ctx(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut regs,
            Some(&aux),
        ));
        let active_bits = super::ops::lane16_bits(active);
        for ch in 0..4 {
            let native = bits(native_out[0][ch]);
            let expected = bits(vm_out[0][ch]);
            for lane in 0..16 {
                if active_bits & (1 << lane) == 0 {
                    continue;
                }
                assert_eq!(native[lane], expected[lane], "channel {ch} lane {lane}");
            }
        }
    }

    fn parity_rounds(prog: &CompiledProgram, kernel: &NativeFragKernel, rounds: u32) {
        let mut rng = Rng(0x9e37_79b9);
        for round in 0..rounds {
            let frag_x = Lane16::from_array(core::array::from_fn(|l| {
                (round as f32 * 0.37 + l as f32 * 1.13) % 97.0 + 0.5
            }));
            let frag_y = Lane16::from_array(core::array::from_fn(|l| {
                (round as f32 * 0.21 + l as f32 * 0.73) % 89.0 + 0.25
            }));
            let active = if round % 3 == 0 {
                mask_from_bits(0x3653)
            } else {
                Lane16::all_ones()
            };
            parity_ctx(prog, kernel, frag_x, frag_y, active, &mut rng);
        }
    }

    const SKIN_PCF_GROUND_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec4 vShadowCoord;
uniform sampler2D uShadowMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
float interleavedGradientNoise(vec2 p) {
  vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
  return fract(magic.z * fract(dot(p, magic.xy)));
}
float unpackDepth(vec4 v) {
  return dot(v, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
float pcf5(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float angle = interleavedGradientNoise(fragCoord) * 6.2831853;
  float s = sin(angle);
  float c = cos(angle);
  vec2 r = vec2(c, s) * texel * 1.5;
  float sum = 0.0;
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy)));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.x, r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.y, r.x))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.x, -r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.y, -r.x))));
  return sum * 0.2;
}
void main() {
  vec3 N = normalize(vec3(0.0, 1.0, 0.0));
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  float shadow = pcf5(proj, 0.003, gl_FragCoord.xy);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff * shadow) + vec3(0.3, 0.32, 0.35) * sp * shadow;
  fragColor = vec4(col, 1.0);
}"#;

    const SKIN_PCF_GROUND_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vWorld;
out vec4 vShadowCoord;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}"#;

    const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const VS_NORMALS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_n;
attribute vec3 a_b;
varying vec3 v_n;
varying vec3 v_b;
void main() { v_n = a_n; v_b = a_b; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    #[test]
    fn skinning_pcf_fuses_taps_and_matches_vm() {
        let prog = compile(
            SKIN_PCF_GROUND_VS,
            SKIN_PCF_GROUND_FS,
            GlApi::WebGl2,
            &[("aPos", 0)],
        );
        let kernel = recognize(&prog, true).expect("skinning ground recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        let dot3_add = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_DOT3 && op.kind() & 0x80 != 0)
            .count();
        let step_add = ops
            .iter()
            .filter(|op| op.kind() & 0x9f == K_STEP_ADD)
            .count();
        let shifted = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_SAMPLE2D && op.kind() & 0x80 != 0)
            .count();
        assert_eq!(ops.len(), 50, "skinning ground tape op count");
        assert_eq!(dot3_add, 5, "every unpackDepth dot adds its alpha channel");
        assert_eq!(step_add, 4, "four accumulated taps fuse step into the sum");
        assert_eq!(shifted, 4, "four offset taps fuse their UV offset");
        assert_eq!(
            tape.uv_delta_count, 2,
            "two rotated offsets share the table"
        );
        assert!(
            tape.num_temps <= 16,
            "skinning ground temps={}",
            tape.num_temps
        );
        parity_rounds(&prog, &kernel, 16);
    }

    #[test]
    fn pcf_fusions_reject_live_intermediates() {
        const FS: &str = r#"
precision highp float;
varying vec2 v_uv;
uniform sampler2D u_tex;
void main() {
  vec4 t = texture2D(u_tex, v_uv);
  float d = dot(t.xyz, vec3(1.0, 1.0 / 255.0, 1.0 / 65025.0));
  float e = d + t.x;
  float f = d * 0.5;
  float g = step(0.5, t.x);
  float h = g + 0.25;
  float k = g * 0.5;
  gl_FragColor = vec4(e, f, h, k);
}
"#;
        let prog = compile(VS_UV, FS, GlApi::WebGl1, &[]);
        let kernel = recognize(&prog, true).expect("negative control recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            !ops.iter().any(|op| op.kind() & 0x9f == K_DOT3_ADD),
            "a live dot result keeps the add separate"
        );
        assert!(
            !ops.iter().any(|op| op.kind() & 0x9f == K_STEP_ADD),
            "a live step result keeps the add separate"
        );
        parity_rounds(&prog, &kernel, 16);
    }

    #[test]
    fn mul_add_chain_fuses_only_when_intermediate_dies() {
        const FS_FUSED: &str = r#"
precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  float t = v_uv.x * u_a.z + u_b.w;
  gl_FragColor = vec4(t, v_uv.y * 2.0, 1.0, 1.0);
}
"#;
        let prog = compile(VS_UV, FS_FUSED, GlApi::WebGl1, &[]);
        let kernel = recognize(&prog, true).expect("muladd shader recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().any(|op| op.kind() & 0x9f == K_MULADD),
            "scalar multiply-add must stay one op"
        );
        parity_rounds(&prog, &kernel, 16);

        const FS_LIVE: &str = r#"
precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  float p = v_uv.x * u_a.z;
  float q = p + u_b.w;
  float r = p * 0.5;
  gl_FragColor = vec4(q, r, 1.0, 1.0);
}
"#;
        let prog = compile(VS_UV, FS_LIVE, GlApi::WebGl1, &[]);
        let kernel = recognize(&prog, true).expect("live product recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            !ops.iter().any(|op| op.kind() & 0x9f == K_MULADD),
            "a live product must not fuse into the add"
        );
        parity_rounds(&prog, &kernel, 16);
    }

    #[test]
    fn norm3_bin_sources_match_the_vm_bit_for_bit() {
        const FS: &str = r#"
precision highp float;
varying vec3 v_n;
varying vec3 v_b;
uniform vec3 u_a;
uniform vec3 u_b;
void main() {
  vec3 a = normalize(u_a - v_n);
  vec3 b = normalize(v_n - u_a);
  vec3 c = normalize(v_n + v_b);
  vec3 d = normalize(u_a + u_b);
  vec3 e = normalize(u_a - u_b);
  gl_FragColor = vec4(a + b + c + d + e, 1.0);
}
"#;
        let prog = compile(VS_NORMALS, FS, GlApi::WebGl1, &[]);
        let kernel = recognize(&prog, true).expect("normals recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected a micro tape");
        };
        let ops = &tape.ops[..tape.len as usize];
        let norm3_bin = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_NORM3_BIN)
            .count();
        assert!(
            norm3_bin >= 5,
            "expected five combined normalize ops, got {norm3_bin}"
        );
        assert!(tape.num_temps <= 16);
        parity_rounds(&prog, &kernel, 32);

        let mut regs = [Lane16::zero(); 32];
        let bad = MicroOp::new(K_NORM3_BIN | (2 << 5), 30, 0, 0, 0);
        assert!(
            !super::ops::tape_norm3_bin(&mut regs, &bad, &[], &[], &[0.0; MAX_TAPE_CONSTS]),
            "destination past the temp file must be rejected"
        );
    }
}
