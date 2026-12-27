// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! IR-matched native fragment kernels. The rasterizer recognizes a whole fragment
//! program once per draw and evaluates it with SIMD lanes, so the hot tile loops run
//! no `ShaderVm` dispatch and no register-file load/store. Recognition is
//! conservative: any op outside a supported shape returns `None` and the VM runs.

use crate::math::{Lane4, Lane16};
pub use crate::shader::gale::TapeAux;
use crate::shader::ir::TextureSampler;
use crate::texture::Fast2DUnit;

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
    /// Runs a fragment body compiled ahead of time to a Gale WASM kernel.
    CompiledWasm(crate::shader::gale::CompiledFragShader),
}

impl NativeFragKernel {
    /// True for a kernel that writes color, so the flush must pack `outs[0]`.
    pub(crate) fn writes_color(self) -> bool {
        !matches!(self, Self::DepthOnly)
    }

    /// True when a micro tape or compiled kernel reads builtins or screen-space derivatives.
    pub(crate) fn needs_aux(&self) -> bool {
        match self {
            Self::Micro(tape) => tape.uses_aux(),
            Self::CompiledWasm(shader) => shader.uses_aux,
            _ => false,
        }
    }

    /// The recognized micro tape when the kernel runs one.
    pub(crate) fn micro_tape(&self) -> Option<&MicroTape> {
        match self {
            Self::Micro(tape) => Some(tape),
            _ => None,
        }
    }

    /// Evaluates the kernel with no pre-resolved sampler table, resolving per batch.
    #[allow(dead_code)]
    pub(crate) fn eval_color(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        active: Lane16,
        outs: &mut [[Lane16; 4]],
        tape_regs: &mut [Lane16; 32],
    ) -> bool {
        let fast_2d = Fast2DTable::empty();
        self.eval_color_fast(
            inputs, uniforms, samplers, &fast_2d, active, outs, tape_regs,
        )
    }

    /// `eval_color` sampling through the pre-resolved `fast_2d` units.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn eval_color_fast(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        fast_2d: &Fast2DTable<'_>,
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
                if let Some(unit) = fast_2d.get(*sampler) {
                    unit.sample_into(&uv[0], &uv[1], &active, out);
                } else {
                    samplers.sample_2d_16(*sampler, &uv[0], &uv[1], &active, out);
                }
                apply_color_mod_in_place(color, inputs, uniforms, out)
            }
            Self::NormalMappedTex2D { .. } => {
                eval_normal_mapped_tex2d(inputs, uniforms, samplers, fast_2d, self, &active, outs)
            }
            Self::Micro(tape) => {
                // A discard tape needs `eval_color_discard`; falling back keeps discards exact.
                if tape.has_discard() {
                    return false;
                }
                eval_tape(
                    tape, inputs, uniforms, samplers, fast_2d, &active, outs, None, tape_regs, None,
                )
            }
            Self::CompiledWasm(shader) => crate::shader::gale::eval_compiled_frag(
                *shader, inputs, uniforms, samplers, fast_2d, active, outs, None, None,
            ),
        }
    }

    /// Evaluates a micro tape with fragment builtins and derivative scale.
    #[allow(dead_code, clippy::too_many_arguments)]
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
        let fast_2d = Fast2DTable::empty();
        self.eval_color_ctx_fast(
            inputs, uniforms, samplers, &fast_2d, active, outs, tape_regs, aux,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn eval_color_ctx_fast(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        fast_2d: &Fast2DTable<'_>,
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
                    tape, inputs, uniforms, samplers, fast_2d, &active, outs, None, tape_regs, aux,
                )
            }
            Self::CompiledWasm(shader) => crate::shader::gale::eval_compiled_frag(
                *shader, inputs, uniforms, samplers, fast_2d, active, outs, None, aux,
            ),
            _ => self.eval_color_fast(inputs, uniforms, samplers, fast_2d, active, outs, tape_regs),
        }
    }

    /// True when the kernel retires lanes through a tape discard op.
    #[allow(dead_code)]
    pub(crate) fn uses_discard(&self) -> bool {
        match self {
            Self::Micro(tape) => tape.has_discard(),
            Self::CompiledWasm(shader) => shader.has_discard,
            _ => false,
        }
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
        let fast_2d = Fast2DTable::empty();
        self.eval_color_discard_ctx_fast(
            inputs,
            uniforms,
            samplers,
            &fast_2d,
            active,
            outs,
            discard_mask,
            tape_regs,
            aux,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn eval_color_discard_ctx_fast(
        &self,
        inputs: &[Lane16],
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
        fast_2d: &Fast2DTable<'_>,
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
                    fast_2d,
                    active,
                    outs,
                    Some(discard_mask),
                    tape_regs,
                    aux,
                )
            }
            Self::CompiledWasm(shader) => crate::shader::gale::eval_compiled_frag(
                *shader,
                inputs,
                uniforms,
                samplers,
                fast_2d,
                active,
                outs,
                Some(discard_mask),
                aux,
            ),
            _ => self.eval_color_fast(inputs, uniforms, samplers, fast_2d, active, outs, tape_regs),
        }
    }
}

/// Pre-resolved 2D sampler units for one kernel, so a batch samples through a direct
/// call instead of the `TextureSampler` vtable and a per-batch resolve.
#[derive(Clone, Copy)]
pub struct Fast2DTable<'a> {
    units: [Option<Fast2DUnit<'a>>; 8],
    /// Bit `s` set when slot `s` was pre-resolved; a set bit with a `None` slot is a
    /// bound unit that is not a single-level fast 2D texture.
    mask: u8,
    /// Host pointer to the draw's Gale 2D descriptors, or zero for the host sampler fallback.
    pub gale_descs_ptr: usize,
    /// Host pointer to the draw's Gale cube descriptors, or zero for the host sampler fallback.
    pub gale_cube_descs_ptr: usize,
    /// Derivative scale for compiled shader inline sampling; `0.5` on coarse VRS quads.
    pub gale_deriv_scale: f32,
}

impl<'a> Fast2DTable<'a> {
    pub(crate) const fn empty() -> Self {
        Self {
            units: [None; 8],
            mask: 0,
            gale_descs_ptr: 0,
            gale_cube_descs_ptr: 0,
            gale_deriv_scale: 1.0,
        }
    }

    /// Resolves the 2D units `kernel` samples once, so no batch resolves them again.
    pub(crate) fn for_kernel(kernel: &NativeFragKernel, samplers: &'a dyn TextureSampler) -> Self {
        let mut table = Self::empty();
        match kernel {
            NativeFragKernel::TexturedModulated { sampler, .. }
            | NativeFragKernel::NormalMappedTex2D { sampler, .. } => {
                table.resolve(*sampler, samplers);
            }
            NativeFragKernel::Micro(tape) => {
                for op in tape.ops() {
                    let sampler = match op.kind() & 0x1f {
                        K_SAMPLE2D => op.c(),
                        K_SAMPLE2D_MULS | K_SAMPLE2D_MADD => ops::fused_sampler(op),
                        _ => continue,
                    };
                    table.resolve(sampler, samplers);
                }
            }
            // The emitted module keeps no tape ops, so resolve every unit once per draw.
            NativeFragKernel::CompiledWasm(_) => {
                for sampler in 0..8u8 {
                    table.resolve(sampler, samplers);
                }
            }
            _ => {}
        }
        table
    }

    #[inline(always)]
    pub fn get(&self, sampler: u8) -> Option<&Fast2DUnit<'a>> {
        if sampler < 8 && (self.mask & (1u8 << sampler)) != 0 {
            return self.units[usize::from(sampler)].as_ref();
        }
        None
    }

    fn resolve(&mut self, sampler: u8, samplers: &'a dyn TextureSampler) {
        if sampler >= 8 || self.mask & (1u8 << sampler) != 0 {
            return;
        }
        self.mask |= 1u8 << sampler;
        self.units[usize::from(sampler)] = samplers.fast_2d_unit(sampler);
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
pub(crate) const SRC_TEMP: u8 = 0;
pub(crate) const SRC_INPUT: u8 = 1;
pub(crate) const SRC_UNIFORM: u8 = 2;
pub(crate) const SRC_CONST: u8 = 3;

/// Tape temporary count; operand indices mask with it so no bounds check runs.
pub(crate) const MAX_TEMPS: usize = 32;
/// Fixed 32-lane temporary file shared by every tape kernel.
type TapeRegs = [Lane16; MAX_TEMPS];
/// Longest tape a kernel stores; covers the 23-tap UnrealBloom Gaussian blur.
const MAX_TAPE_OPS: usize = 109;
/// Most texture samples a tape may carry; covers the 23-tap UnrealBloom Gaussian blur.
const MAX_TAPE_SAMPLES: u8 = 24;
/// Largest window of literal constants a tape can address. Power of two so the operand
/// decoder masks a six-bit constant slot with `MAX_TAPE_CONSTS - 1`.
pub(crate) const MAX_TAPE_CONSTS: usize = 32;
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

pub(crate) const K_MOV: u8 = 0;
pub(crate) const K_NEG: u8 = 1;
pub(crate) const K_ADD: u8 = 2;
pub(crate) const K_SUB: u8 = 3;
pub(crate) const K_MUL: u8 = 4;
pub(crate) const K_MULADD: u8 = 5;
pub(crate) const K_DIV: u8 = 6;
pub(crate) const K_MAX: u8 = 7;
pub(crate) const K_MIN: u8 = 8;
pub(crate) const K_CMP: u8 = 9;
pub(crate) const K_SELECT: u8 = 10;
pub(crate) const K_CLAMP: u8 = 11;
pub(crate) const K_POW: u8 = 12;
pub(crate) const K_DOT3: u8 = 13;
pub(crate) const K_NORM3: u8 = 14;
pub(crate) const K_VADD: u8 = 15;
pub(crate) const K_VSUB: u8 = 16;
pub(crate) const K_VMUL: u8 = 17;
pub(crate) const K_VMULS: u8 = 18;
pub(crate) const K_VFMADD: u8 = 19;
pub(crate) const K_VFMADDS: u8 = 20;
pub(crate) const K_SAMPLE2D: u8 = 21;
pub(crate) const K_AND: u8 = 22;
pub(crate) const K_DISCARD_IF: u8 = 23;
pub(crate) const K_DISCARD_CMP: u8 = 24;
pub(crate) const K_SQRT: u8 = 25;
pub(crate) const K_RSQRT: u8 = 26;
/// Loads a contiguous input, uniform or literal run into temporaries.
pub(crate) const K_LOAD: u8 = 27;
/// Samples 2D and multiplies the sampled channels by a scalar weight.
pub(crate) const K_SAMPLE2D_MULS: u8 = 28;
/// Samples 2D and accumulates `sample * weight` into the destination run in place.
pub(crate) const K_SAMPLE2D_MADD: u8 = 29;
/// Adds or subtracts two 3-lane runs and normalizes the result; `c` holds the sub flag.
pub(crate) const K_NORM3_BIN: u8 = 30;
/// Computes a 3-component dot product and takes its maximum with a scalar operand.
pub(crate) const K_DOT3_MAX: u8 = 31;
/// Extension ops share `K_DOT3_MAX`'s low five bits and set bit 7; `c` selects the op.
pub(crate) const K_EXT: u8 = 0x80 | K_DOT3_MAX;
/// `K_EXT` discriminators stored in the encoded `c` byte.
pub(crate) const EXT_SIN: u8 = 0;
pub(crate) const EXT_DFDX: u8 = 1;
pub(crate) const EXT_DFDY: u8 = 2;
pub(crate) const EXT_FWIDTH: u8 = 3;
pub(crate) const EXT_FRAG_X: u8 = 4;
pub(crate) const EXT_FRAG_Y: u8 = 5;
pub(crate) const EXT_VADDS: u8 = 6;
pub(crate) const EXT_VSUBS: u8 = 7;
pub(crate) const EXT_VSUBR: u8 = 8;
pub(crate) const EXT_COS: u8 = 9;
pub(crate) const EXT_ABS: u8 = 10;
pub(crate) const EXT_MUL_SIN: u8 = 11;
pub(crate) const EXT_MUL_COS: u8 = 12;
pub(crate) const EXT_FLOOR: u8 = 13;
pub(crate) const EXT_FRACT: u8 = 14;
pub(crate) const EXT_EXP: u8 = 15;
pub(crate) const EXT_EXP2: u8 = 16;
pub(crate) const EXT_LOG: u8 = 17;
pub(crate) const EXT_LOG2: u8 = 18;
pub(crate) const EXT_VNEG: u8 = 19;
pub(crate) const EXT_VABS: u8 = 20;
pub(crate) const EXT_VSQRT: u8 = 21;
pub(crate) const EXT_VFLOOR: u8 = 22;
pub(crate) const EXT_VFRACT: u8 = 23;
pub(crate) const EXT_VEXP: u8 = 24;
pub(crate) const EXT_VEXP2: u8 = 25;
pub(crate) const EXT_VSIN: u8 = 26;
pub(crate) const EXT_VCOS: u8 = 27;
pub(crate) const EXT_VMAXS: u8 = 28;
pub(crate) const EXT_VMINS: u8 = 29;
pub(crate) const EXT_VDIVS: u8 = 30;
pub(crate) const EXT_VSTEPS: u8 = 31;
pub(crate) const EXT_VSTEPR: u8 = 32;
pub(crate) const EXT_VDIVR: u8 = 33;
pub(crate) const EXT_REFLECT3: u8 = 34;
pub(crate) const EXT_SINCOS: u8 = 35;
pub(crate) const EXT_SAMPLE2D_LOD: u8 = 36;
pub(crate) const EXT_SAMPLE_CUBE: u8 = 37;
pub(crate) const EXT_SAMPLE_CUBE_LOD: u8 = 38;
pub(crate) const EXT_SAMPLE2D_SHADOW: u8 = 39;

/// Fused micro-op kinds that reuse a base opcode with bit 7 set. Each keeps the operands
/// needed to reproduce the unfused pair or triple bit for bit.
pub(crate) const K_VMUL_ADD: u8 = 0x80 | K_VADD;
pub(crate) const K_VMUL_SUB: u8 = 0x80 | K_VSUB;
pub(crate) const K_VMUL_MUL: u8 = 0x80 | K_VMUL;
pub(crate) const K_VMUL_SUBR: u8 = 0x80 | K_VMULS;
pub(crate) const K_SUB_DIV_CLAMP: u8 = 0x80 | K_CLAMP;
pub(crate) const K_LEN2: u8 = 0x80 | K_SQRT;
pub(crate) const K_MULADD_SIN: u8 = 0x80 | K_MULADD;
pub(crate) const K_VSELECT: u8 = 0x80 | K_SELECT;
pub(crate) const K_VFMSUB_S: u8 = 0x80 | K_VFMADDS;
pub(crate) const K_SMOOTHSTEP: u8 = 0x80 | K_MUL;
pub(crate) const K_SMOOTHSTEP_PRE: u8 = 0x80 | K_DIV;
pub(crate) const K_NOT: u8 = 0x80 | K_NEG;
pub(crate) const K_VMIXS: u8 = 0x80 | K_POW;
pub(crate) const K_VCLAMPS: u8 = 0x80 | K_MIN;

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
    pub(crate) fn kind(&self) -> u8 {
        self.head as u8
    }

    #[inline(always)]
    pub(crate) fn dst(&self) -> u8 {
        (self.head >> 8) as u8
    }

    #[inline(always)]
    pub(crate) fn a(&self) -> u8 {
        (self.head >> 16) as u8
    }

    #[inline(always)]
    pub(crate) fn b(&self) -> u8 {
        (self.head >> 24) as u8
    }

    #[inline(always)]
    pub(crate) fn c(&self) -> u8 {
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
    uniforms: u16,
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
    pub(crate) fn has_discard(&self) -> bool {
        self.discard
    }

    fn needs_scratch(&self) -> bool {
        self.flags & FLAG_NEEDS_SCRATCH != 0
    }

    fn has_fused(&self) -> bool {
        self.flags & FLAG_HAS_FUSED != 0
    }

    pub(crate) fn uses_aux(&self) -> bool {
        self.flags & FLAG_USES_AUX != 0
    }

    /// True when the tape has at least two 2D sample ops, so a cached `Fast2DUnit`
    /// lookup can amortize across taps instead of running once per single-tap batch.
    fn multi_sample(&self) -> bool {
        self.flags & FLAG_MULTI_SAMPLE != 0
    }

    /// The tape's ops, without the unused tail of the fixed-size table.
    pub(crate) fn ops(&self) -> &[MicroOp] {
        &self.ops[..usize::from(self.len)]
    }

    /// The tape's literal constant table.
    pub(crate) fn consts(&self) -> &[f32] {
        &self.consts
    }

    /// Highest varying slot read plus one.
    pub(crate) fn inputs(&self) -> u8 {
        self.inputs
    }

    /// Highest uniform index read plus one.
    pub(crate) fn uniforms(&self) -> u16 {
        self.uniforms
    }

    /// Highest temporary index written plus one.
    pub(crate) fn num_temps(&self) -> u8 {
        self.num_temps
    }

    /// The four color output operands.
    pub(crate) fn out(&self) -> [u8; 4] {
        self.out
    }

    /// Number of entries used in the scalar UV delta table.
    pub(crate) fn uv_delta_count(&self) -> u8 {
        self.uv_delta_count
    }
}

#[cfg(test)]
mod fast_2d_table_tests {
    use super::*;
    use crate::texture::{
        BoundSamplers, SamplerState, TexDataType, TexFormat, Texture, TextureTarget, UnpackParams,
    };

    fn pot_texture() -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        let px = [0x7F; 4 * 4 * 4];
        tex.upload_2d(
            0,
            0,
            4,
            4,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&px),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    #[test]
    fn fast_2d_table_resolves_only_the_kernels_sampler_bits() {
        let tex = pot_texture();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(3, &tex, SamplerState::default()));
        let kernel = NativeFragKernel::TexturedModulated {
            uv_slot: 0,
            sampler: 3,
            color: ColorMod::None,
        };
        let table = Fast2DTable::for_kernel(&kernel, &bound);
        assert_eq!(table.mask, 1 << 3, "only the kernel's sampler bit is set");
        assert!(table.get(3).is_some(), "sampler 3 resolves to a fast unit");
        assert!(table.get(0).is_none(), "an unreferenced sampler stays None");
        assert!(
            table.get(9).is_none(),
            "a sampler past the table stays None"
        );
        let none = Fast2DTable::for_kernel(&NativeFragKernel::DepthOnly, &bound);
        assert_eq!(none.mask, 0, "a kernel with no 2D sample resolves nothing");
        assert!(Fast2DTable::empty().get(3).is_none());
    }
}
