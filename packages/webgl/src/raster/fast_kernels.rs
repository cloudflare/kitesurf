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
