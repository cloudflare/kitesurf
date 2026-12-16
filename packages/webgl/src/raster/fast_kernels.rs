// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! IR-matched native fragment kernels. The rasterizer recognizes a whole fragment
//! program once per draw and evaluates it with SIMD lanes, so the hot tile loops run
//! no `ShaderVm` dispatch and no register-file load/store. Recognition is
//! conservative: any op outside a supported shape returns `None` and the VM runs.

use crate::math::{Lane4, Lane16};
use crate::shader::ir::{
    builtin_id, CmpOp, CompiledShader, Op, TextureSampler, TrivialFragment, VecBinOp, VecUnOp,
};
use crate::shader::CompiledProgram;
use crate::texture::Fast2DUnit;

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
    #[allow(dead_code)]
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
        *discard_mask = 0;
        match self {
            Self::Micro(tape) => eval_tape_owned(
                tape,
                inputs,
                uniforms,
                samplers,
                active,
                outs,
                Some(discard_mask),
                tape_regs,
                None,
            ),
            _ => self.eval_color(inputs, uniforms, samplers, active, outs, tape_regs),
        }
    }
}

/// Writes `normalize(n).xy`, negated and scaled per axis, into `u` and `v` one quad at a
/// time so only one quad's normal components stay live across the reciprocal square root.
#[inline(always)]
fn normal_uv_into(
    n: &[Lane16; 3],
    uv_scale: &[f32; 2],
    uv_bias: &[f32; 2],
    neg: [bool; 2],
    fused: bool,
    u: &mut Lane16,
    v: &mut Lane16,
) {
    let lim = Lane4::splat_f32(1e-8);
    let s0 = Lane4::splat_f32(uv_scale[0]);
    let s1 = Lane4::splat_f32(uv_scale[1]);
    let b0 = Lane4::splat_f32(uv_bias[0]);
    let b1 = Lane4::splat_f32(uv_bias[1]);
    let sign_u = Lane4::splat_f32(f32::from_bits((neg[0] as u32) << 31));
    let sign_v = Lane4::splat_f32(f32::from_bits((neg[1] as u32) << 31));
    for q in 0..4 {
        let x = n[0].0[q];
        let y = n[1].0[q];
        let z = n[2].0[q];
        let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
        let inv = d.max(lim).rsqrt();
        let uq = x.mul(inv).xor(sign_u);
        let vq = y.mul(inv).xor(sign_v);
        u.0[q] = if fused {
            uq.mul_add(s0, b0)
        } else {
            uq.mul(s0).add(b0)
        };
        v.0[q] = if fused {
            vq.mul_add(s1, b1)
        } else {
            vq.mul(s1).add(b1)
        };
    }
}

/// Normal-mapped textured kernel. Borrows the next output row as UV scratch when the caller
/// has one, so the hot path keeps no UV array on the shadow stack.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_normal_mapped_tex2d(
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    kernel: &NativeFragKernel,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
) -> bool {
    let NativeFragKernel::NormalMappedTex2D {
        normal_slot,
        uv_scale,
        uv_bias,
        neg,
        fused,
        sampler,
        color,
    } = kernel
    else {
        return false;
    };
    let normal_slot = *normal_slot as usize;
    let Some((out, rest)) = outs.split_first_mut() else {
        return false;
    };
    let Some(scratch) = rest.first_mut() else {
        return eval_normal_mapped_tex2d_local(
            inputs,
            uniforms,
            samplers,
            normal_slot,
            uv_scale,
            uv_bias,
            *neg,
            *fused,
            *sampler,
            color,
            active,
            out,
        );
    };
    let Some(n) = inputs
        .get(normal_slot..normal_slot + 3)
        .and_then(|v| <&[Lane16; 3]>::try_from(v).ok())
    else {
        return false;
    };
    let (u_row, v_row) = scratch.split_at_mut(1);
    normal_uv_into(
        n,
        uv_scale,
        uv_bias,
        *neg,
        *fused,
        &mut u_row[0],
        &mut v_row[0],
    );
    samplers.sample_2d_16(*sampler, &u_row[0], &v_row[0], active, out);
    apply_color_mod_in_place(color, inputs, uniforms, out)
}

/// Cold normal-mapped path for callers whose output slice has no spare row.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_normal_mapped_tex2d_local(
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    normal_slot: usize,
    uv_scale: &[f32; 2],
    uv_bias: &[f32; 2],
    neg: [bool; 2],
    fused: bool,
    sampler: u8,
    color: &ColorMod,
    active: &Lane16,
    out: &mut [Lane16; 4],
) -> bool {
    let Some(n) = inputs
        .get(normal_slot..normal_slot + 3)
        .and_then(|v| <&[Lane16; 3]>::try_from(v).ok())
    else {
        return false;
    };
    let mut uv = [Lane16::zero(); 2];
    let (u_row, v_row) = uv.split_at_mut(1);
    normal_uv_into(
        n,
        uv_scale,
        uv_bias,
        neg,
        fused,
        &mut u_row[0],
        &mut v_row[0],
    );
    samplers.sample_2d_16(sampler, &uv[0], &uv[1], active, out);
    apply_color_mod_in_place(color, inputs, uniforms, out)
}

/// Resolves one affine factor to its 16 lanes; `None` when the source slot is missing.
fn resolve_leaf(leaf: Leaf, inputs: &[Lane16], uniforms: &[f32]) -> Option<Lane16> {
    match leaf {
        Leaf::Const(bits) => Some(Lane16::splat_f32(f32::from_bits(bits))),
        Leaf::Uniform(idx) => uniforms.get(idx as usize).map(|v| Lane16::splat_f32(*v)),
        Leaf::Input(slot) => inputs.get(slot as usize).copied(),
    }
}

/// Applies a recognized `ColorMod` to sampled RGBA in place; false when a varying slot is missing.
#[inline(never)]
fn apply_color_mod_in_place(
    mod_: &ColorMod,
    inputs: &[Lane16],
    uniforms: &[f32],
    out: &mut [Lane16; 4],
) -> bool {
    match mod_ {
        ColorMod::None => {}
        ColorMod::Constant(c) => {
            for (ch, dst) in out.iter_mut().enumerate() {
                *dst = dst.mul(Lane16::splat_f32(c[ch]));
            }
        }
        ColorMod::Uniform { offset } => {
            let o = *offset as usize;
            for (ch, dst) in out.iter_mut().enumerate() {
                let m = uniforms.get(o + ch).copied().unwrap_or(0.0);
                *dst = dst.mul(Lane16::splat_f32(m));
            }
        }
        ColorMod::Varying { slot } => {
            let m = *slot as usize;
            let Some(mods) = inputs.get(m..m + 4) else {
                return false;
            };
            for (ch, dst) in out.iter_mut().enumerate() {
                let Some(modifier) = mods.get(ch) else {
                    return false;
                };
                *dst = dst.mul(*modifier);
            }
        }
        ColorMod::SampleRgbConstAlpha(alpha) => {
            out[3] = Lane16::splat_f32(*alpha);
        }
        ColorMod::Affine { scale, bias, fused } => {
            for (ch, dst) in out.iter_mut().enumerate() {
                let Some(s) = resolve_leaf(scale[ch], inputs, uniforms) else {
                    return false;
                };
                let Some(b) = resolve_leaf(bias[ch], inputs, uniforms) else {
                    return false;
                };
                *dst = if *fused {
                    dst.mul_add(s, b)
                } else {
                    dst.mul(s).add(b)
                };
            }
        }
    }
    true
}

/// Recognizes the whole fragment stage. `writes_color` is false when every color
/// output is masked, which makes the fragment program irrelevant to the result.
/// Discard shaders stay on the VM unless `recognize_opts` opts in.
pub(crate) fn recognize(program: &CompiledProgram, writes_color: bool) -> Option<NativeFragKernel> {
    recognize_opts(program, writes_color, false)
}

/// Recognizes the whole fragment stage; `allow_discard` permits a tape carrying `discard`.
pub(crate) fn recognize_opts(
    program: &CompiledProgram,
    writes_color: bool,
    allow_discard: bool,
) -> Option<NativeFragKernel> {
    let fs = &program.fs;
    let refl = &fs.reflection;
    if refl.writes_frag_depth {
        return None;
    }
    if refl.uses_discard && (!allow_discard || !writes_color) {
        return None;
    }
    if !writes_color {
        return Some(NativeFragKernel::DepthOnly);
    }
    if let Some(trivial) = refl.trivial {
        if !refl.uses_discard {
            match trivial {
                TrivialFragment::VaryingColor { varying_slot } => {
                    return Some(NativeFragKernel::VaryingColor {
                        slot: varying_slot,
                        has_alpha: true,
                        alpha_const: 1.0,
                    });
                }
                TrivialFragment::Sampled2D {
                    sampler_slot,
                    uv_varying_slot,
                } => {
                    return Some(NativeFragKernel::TexturedModulated {
                        uv_slot: uv_varying_slot,
                        sampler: sampler_slot,
                        color: ColorMod::None,
                    });
                }
                _ => {}
            }
        }
    }
    // Reflection is authoritative and survives compaction; the wide stream only
    // exists for shaders `compact_for_program` could not lower.
    if !fs.ops.is_empty() {
        if !refl.uses_discard {
            if let Some(kernel) = recognize_ops(fs) {
                return Some(kernel);
            }
        }
        return recognize_tape(fs, allow_discard);
    }
    None
}

/// A leaf source a kernel can splat: an interpolated varying, a literal, or a uniform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Leaf {
    Input(u16),
    Const(u32),
    Uniform(u16),
}

/// Resolved UV source for a sample: a varying pair or a normal-mapped projection.
#[derive(Clone, Copy, Debug, PartialEq)]
enum UvSource {
    Varying(u16),
    NormalMapped {
        normal_slot: u16,
        uv_scale: [f32; 2],
        uv_bias: [f32; 2],
        neg: [bool; 2],
        fused: bool,
    },
}

/// One tracked register: a leaf, a normalized varying component, or a sample channel.
#[derive(Clone, Copy)]
enum Val {
    Leaf(Leaf),
    Normal {
        normal_slot: u16,
        axis: u8,
        neg: bool,
    },
    NormalScaled {
        normal_slot: u16,
        axis: u8,
        neg: bool,
        scale: f32,
    },
    NormalUv {
        normal_slot: u16,
        axis: u8,
        neg: bool,
        scale: f32,
        bias: f32,
        fused: bool,
    },
    Sample {
        sampler: u8,
        uv: UvSource,
        channel: u8,
    },
    Scaled {
        sampler: u8,
        uv: UvSource,
        channel: u8,
        factor: Leaf,
    },
    Affine {
        sampler: u8,
        uv: UvSource,
        channel: u8,
        scale: Leaf,
        bias: Leaf,
        fused: bool,
    },
}

/// True for any op that ends a straight-line block or retires lanes.
fn is_control(op: &Op) -> bool {
    matches!(
        op,
        Op::Jump { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. }
            | Op::LoopEnd { .. }
            | Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::EndIfExit { .. }
            | Op::ReturnVec4 { .. }
            | Op::Discard
    )
}

/// Writes `value` into a register; later writes overwrite it, as the register file does.
fn store_reg(src: &mut [Option<Val>], idx: usize, value: Val) -> bool {
    match src.get_mut(idx) {
        Some(slot) => {
            *slot = Some(value);
            true
        }
        None => false,
    }
}

fn get_reg(src: &[Option<Val>], idx: u16) -> Option<Val> {
    src.get(idx as usize).copied().flatten()
}

fn const_f32(v: Val) -> Option<f32> {
    match v {
        Val::Leaf(Leaf::Const(bits)) => Some(f32::from_bits(bits)),
        _ => None,
    }
}

fn combine_mul(a: Val, b: Val) -> Option<Val> {
    let scaled = |s: Val, f: Val| match (s, f) {
        (
            Val::Sample {
                sampler,
                uv,
                channel,
            },
            Val::Leaf(factor),
        ) => Some(Val::Scaled {
            sampler,
            uv,
            channel,
            factor,
        }),
        _ => None,
    };
    if let Some(value) = scaled(a, b).or_else(|| scaled(b, a)) {
        return Some(value);
    }
    let normal_scaled = |n: Val, c: Val| match n {
        Val::Normal {
            normal_slot,
            axis,
            neg,
        } => {
            let scale = const_f32(c)?;
            Some(Val::NormalScaled {
                normal_slot,
                axis,
                neg,
                scale,
            })
        }
        _ => None,
    };
    normal_scaled(a, b).or_else(|| normal_scaled(b, a))
}

/// Builds `sample * scale + bias` from one `MulAdd`, matching the VM's fused evaluation.
fn combine_affine(a: Val, b: Val, c: Val) -> Option<Val> {
    let (
        Val::Sample {
            sampler,
            uv,
            channel,
        },
        Val::Leaf(scale),
        Val::Leaf(bias),
    ) = (a, b, c)
    else {
        return None;
    };
    Some(Val::Affine {
        sampler,
        uv,
        channel,
        scale,
        bias,
        fused: true,
    })
}

/// Builds an unfused `sample * scale + bias` from a `Mul` result plus a `Leaf` bias.
fn combine_add(a: Val, b: Val) -> Option<Val> {
    match (a, b) {
        (
            Val::Scaled {
                sampler,
                uv,
                channel,
                factor,
            },
            Val::Leaf(bias),
        ) => Some(Val::Affine {
            sampler,
            uv,
            channel,
            scale: factor,
            bias,
            fused: false,
        }),
        _ => None,
    }
}

fn mul_val(a: Val, b: Val) -> Option<Val> {
    if let Some(value) = combine_mul(a, b) {
        return Some(value);
    }
    let normal_scaled = |n: Val, c: Val| match n {
        Val::Normal {
            normal_slot,
            axis,
            neg,
        } => {
            let scale = const_f32(c)?;
            Some(Val::NormalScaled {
                normal_slot,
                axis,
                neg,
                scale,
            })
        }
        _ => None,
    };
    normal_scaled(a, b).or_else(|| normal_scaled(b, a))
}

fn add_val(a: Val, b: Val) -> Option<Val> {
    if let Some(value) = combine_add(a, b) {
        return Some(value);
    }
    match (a, b) {
        (
            Val::NormalScaled {
                normal_slot,
                axis,
                neg,
                scale,
            },
            Val::Leaf(Leaf::Const(bits)),
        )
        | (
            Val::Leaf(Leaf::Const(bits)),
            Val::NormalScaled {
                normal_slot,
                axis,
                neg,
                scale,
            },
        ) => {
            let bias = f32::from_bits(bits);
            Some(Val::NormalUv {
                normal_slot,
                axis,
                neg,
                scale,
                bias,
                fused: false,
            })
        }
        _ => None,
    }
}

fn mul_add_val(a: Val, b: Val, c: Val) -> Option<Val> {
    if let Some(value) = combine_affine(a, b, c) {
        return Some(value);
    }
    let fused = |n: Val, s: Val, c: Val| match n {
        Val::Normal {
            normal_slot,
            axis,
            neg,
        } => {
            let scale = const_f32(s)?;
            let bias = const_f32(c)?;
            Some(Val::NormalUv {
                normal_slot,
                axis,
                neg,
                scale,
                bias,
                fused: true,
            })
        }
        _ => None,
    };
    fused(a, b, c).or_else(|| fused(b, a, c))
}

/// Resolves the two UV registers to a varying pair or a normal-mapped projection.
fn uv_source_of(src: &[Option<Val>], u: u16, v: u16) -> Option<UvSource> {
    if let (Some(Val::Leaf(Leaf::Input(su))), Some(Val::Leaf(Leaf::Input(sv)))) =
        (get_reg(src, u), get_reg(src, v))
    {
        if sv == su.wrapping_add(1) {
            return Some(UvSource::Varying(su));
        }
    }
    let (
        Some(Val::NormalUv {
            normal_slot: ns_u,
            axis: ax_u,
            neg: neg_u,
            scale: sc_u,
            bias: bi_u,
            fused: f_u,
        }),
        Some(Val::NormalUv {
            normal_slot: ns_v,
            axis: ax_v,
            neg: neg_v,
            scale: sc_v,
            bias: bi_v,
            fused: f_v,
        }),
    ) = (get_reg(src, u), get_reg(src, v))
    else {
        return None;
    };
    if ns_u != ns_v || ax_u != 0 || ax_v != 1 || f_u != f_v {
        return None;
    }
    Some(UvSource::NormalMapped {
        normal_slot: ns_u,
        uv_scale: [sc_u, sc_v],
        uv_bias: [bi_u, bi_v],
        neg: [neg_u, neg_v],
        fused: f_u,
    })
}

fn textured_kernel(uv: UvSource, sampler: u8, color: ColorMod) -> NativeFragKernel {
    match uv {
        UvSource::Varying(uv_slot) => NativeFragKernel::TexturedModulated {
            uv_slot,
            sampler,
            color,
        },
        UvSource::NormalMapped {
            normal_slot,
            uv_scale,
            uv_bias,
            neg,
            fused,
        } => NativeFragKernel::NormalMappedTex2D {
            normal_slot,
            uv_scale,
            uv_bias,
            neg,
            fused,
            sampler,
            color,
        },
    }
}

/// Builds a `ColorMod` from the per-channel factors of a modulated sample.
fn color_mod_of(factors: [Leaf; 4]) -> Option<ColorMod> {
    let mut constant = [0.0f32; 4];
    let mut all_const = true;
    for (ch, leaf) in factors.iter().enumerate() {
        match *leaf {
            Leaf::Const(bits) => constant[ch] = f32::from_bits(bits),
            _ => all_const = false,
        }
    }
    if all_const {
        return Some(ColorMod::Constant(constant));
    }
    if let [Leaf::Uniform(u0), Leaf::Uniform(u1), Leaf::Uniform(u2), Leaf::Uniform(u3)] = factors {
        if u1 == u0.wrapping_add(1) && u2 == u1.wrapping_add(1) && u3 == u2.wrapping_add(1) {
            return Some(ColorMod::Uniform { offset: u0 });
        }
        return None;
    }
    if let [Leaf::Input(s0), Leaf::Input(s1), Leaf::Input(s2), Leaf::Input(s3)] = factors {
        if s1 == s0.wrapping_add(1) && s2 == s1.wrapping_add(1) && s3 == s2.wrapping_add(1) {
            return Some(ColorMod::Varying { slot: s0 });
        }
    }
    None
}

/// Analyzes a wide fragment stream that reflection did not classify.
fn recognize_ops(fs: &CompiledShader) -> Option<NativeFragKernel> {
    // A `gl_FragColor = ...` shader ends in one lane-retiring `ReturnVec4`, not control flow.
    let body = match fs.ops.split_last() {
        Some((Op::ReturnVec4 { .. }, body)) => body,
        _ => &fs.ops[..],
    };
    if body.iter().chain(fs.setup_ops.iter()).any(is_control) {
        return None;
    }
    let mut src: Vec<Option<Val>> = vec![None; fs.num_regs];
    for &(reg, v) in &fs.const_inits {
        if !store_reg(&mut src, reg as usize, Val::Leaf(Leaf::Const(v.to_bits()))) {
            return None;
        }
    }
    for &(reg, idx) in &fs.uniform_inits {
        if !store_reg(&mut src, reg as usize, Val::Leaf(Leaf::Uniform(idx))) {
            return None;
        }
    }
    let mut stores: [Option<Val>; 4] = [None; 4];
    for op in fs.setup_ops.iter().chain(fs.ops.iter()) {
        match *op {
            Op::LoadInput { dst, slot } => {
                if !store_reg(&mut src, dst as usize, Val::Leaf(Leaf::Input(slot))) {
                    return None;
                }
            }
            Op::VecLoadInput { dst, slot, count } => {
                for c in 0..count as u16 {
                    let value = Val::Leaf(Leaf::Input(slot.wrapping_add(c)));
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::LoadConst { dst, idx } => {
                let bits = *fs.const_pool.get(idx as usize)?;
                if !store_reg(&mut src, dst as usize, Val::Leaf(Leaf::Const(bits))) {
                    return None;
                }
            }
            Op::Mov { dst, src: from } | Op::MaskedMov { dst, src: from } => {
                let value = get_reg(&src, from)?;
                if !store_reg(&mut src, dst as usize, value) {
                    return None;
                }
            }
            Op::VecMov {
                count,
                dst,
                src: from,
            }
            | Op::VecMaskedMov {
                count,
                dst,
                src: from,
            } => {
                for c in 0..count as u16 {
                    let value = get_reg(&src, from.wrapping_add(c))?;
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::Sample2D { dst, sampler, u, v } => {
                let uv = uv_source_of(&src, u, v)?;
                for c in 0..4u16 {
                    let value = Val::Sample {
                        sampler,
                        uv,
                        channel: c as u8,
                    };
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::Norm3 { dst, src: base } => {
                let Some(Val::Leaf(Leaf::Input(slot0))) = get_reg(&src, base) else {
                    return None;
                };
                for k in 1..3u16 {
                    let Some(Val::Leaf(Leaf::Input(slot))) = get_reg(&src, base + k) else {
                        return None;
                    };
                    if slot != slot0.wrapping_add(k) {
                        return None;
                    }
                }
                for k in 0..3u16 {
                    let value = Val::Normal {
                        normal_slot: slot0,
                        axis: k as u8,
                        neg: false,
                    };
                    if !store_reg(&mut src, dst.wrapping_add(k) as usize, value) {
                        return None;
                    }
                }
            }
            Op::Neg { dst, src: from } => {
                let value = match get_reg(&src, from)? {
                    Val::Normal {
                        normal_slot,
                        axis,
                        neg,
                    } => Val::Normal {
                        normal_slot,
                        axis,
                        neg: !neg,
                    },
                    Val::NormalScaled {
                        normal_slot,
                        axis,
                        neg,
                        scale,
                    } => Val::NormalScaled {
                        normal_slot,
                        axis,
                        neg: !neg,
                        scale,
                    },
                    Val::NormalUv {
                        normal_slot,
                        axis,
                        neg,
                        scale,
                        bias,
                        fused,
                    } => Val::NormalUv {
                        normal_slot,
                        axis,
                        neg: !neg,
                        scale,
                        bias,
                        fused,
                    },
                    _ => return None,
                };
                if !store_reg(&mut src, dst as usize, value) {
                    return None;
                }
            }
            Op::Mul { dst, a, b } => {
                let value = mul_val(get_reg(&src, a)?, get_reg(&src, b)?)?;
                if !store_reg(&mut src, dst as usize, value) {
                    return None;
                }
            }
            Op::Add { dst, a, b } => {
                let value = add_val(get_reg(&src, a)?, get_reg(&src, b)?)?;
                if !store_reg(&mut src, dst as usize, value) {
                    return None;
                }
            }
            Op::MulAdd { dst, a, b, c } => {
                let value = mul_add_val(get_reg(&src, a)?, get_reg(&src, b)?, get_reg(&src, c)?)?;
                if !store_reg(&mut src, dst as usize, value) {
                    return None;
                }
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
                for l in 0..count as u16 {
                    let value = mul_add_val(
                        get_reg(&src, a.wrapping_add(l))?,
                        get_reg(&src, b.wrapping_add(l))?,
                        get_reg(&src, c.wrapping_add(l))?,
                    )?;
                    if !store_reg(&mut src, dst.wrapping_add(l) as usize, value) {
                        return None;
                    }
                }
            }
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            } => {
                let factor = get_reg(&src, s)?;
                for l in 0..count as u16 {
                    let value = mul_add_val(
                        get_reg(&src, a.wrapping_add(l))?,
                        factor,
                        get_reg(&src, c.wrapping_add(l))?,
                    )?;
                    if !store_reg(&mut src, dst.wrapping_add(l) as usize, value) {
                        return None;
                    }
                }
            }
            Op::VecBin {
                op: VecBinOp::Mul,
                count,
                dst,
                a,
                b,
            } => {
                for c in 0..count as u16 {
                    let value = mul_val(
                        get_reg(&src, a.wrapping_add(c))?,
                        get_reg(&src, b.wrapping_add(c))?,
                    )?;
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::VecBin {
                op: VecBinOp::Add,
                count,
                dst,
                a,
                b,
            } => {
                for c in 0..count as u16 {
                    let value = add_val(
                        get_reg(&src, a.wrapping_add(c))?,
                        get_reg(&src, b.wrapping_add(c))?,
                    )?;
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::VecBinS {
                op: VecBinOp::Mul,
                count,
                dst,
                a,
                s,
            } => {
                let factor = get_reg(&src, s)?;
                for c in 0..count as u16 {
                    let value = mul_val(get_reg(&src, a.wrapping_add(c))?, factor)?;
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::VecBinS {
                op: VecBinOp::Add,
                count,
                dst,
                a,
                s,
            } => {
                let factor = get_reg(&src, s)?;
                for c in 0..count as u16 {
                    let value = add_val(get_reg(&src, a.wrapping_add(c))?, factor)?;
                    if !store_reg(&mut src, dst.wrapping_add(c) as usize, value) {
                        return None;
                    }
                }
            }
            Op::StoreOutput { slot, src: from } => {
                let value = get_reg(&src, from)?;
                let slot = stores.get_mut(slot as usize)?;
                if slot.is_some() {
                    return None;
                }
                *slot = Some(value);
            }
            Op::ReturnVec4 { src: base } => {
                for (c, slot) in stores.iter_mut().enumerate() {
                    if slot.is_some() {
                        return None;
                    }
                    *slot = Some(get_reg(&src, base.wrapping_add(c as u16))?);
                }
            }
            _ => return None,
        }
    }
    let mut values = [Val::Leaf(Leaf::Const(0)); 4];
    for (i, slot) in stores.iter().enumerate() {
        values[i] = (*slot)?;
    }
    classify_values(values)
}

fn classify_values(values: [Val; 4]) -> Option<NativeFragKernel> {
    // A contiguous varying write, optionally with a constant alpha in the fourth channel.
    if let [Val::Leaf(Leaf::Input(s0)), Val::Leaf(Leaf::Input(s1)), Val::Leaf(Leaf::Input(s2)), Val::Leaf(Leaf::Input(s3))] =
        values
    {
        if s1 == s0.wrapping_add(1) && s2 == s1.wrapping_add(1) && s3 == s2.wrapping_add(1) {
            return Some(NativeFragKernel::VaryingColor {
                slot: s0,
                has_alpha: true,
                alpha_const: 1.0,
            });
        }
    }
    if let [Val::Leaf(Leaf::Input(s0)), Val::Leaf(Leaf::Input(s1)), Val::Leaf(Leaf::Input(s2)), Val::Leaf(Leaf::Const(bits))] =
        values
    {
        if s1 == s0.wrapping_add(1) && s2 == s1.wrapping_add(1) {
            return Some(NativeFragKernel::VaryingColor {
                slot: s0,
                has_alpha: false,
                alpha_const: f32::from_bits(bits),
            });
        }
    }
    // `vec4(texture2D(t, uv).rgb, a)`: three sampled channels plus a literal alpha.
    if let [Val::Sample {
        sampler,
        uv,
        channel: 0,
    }, Val::Sample {
        sampler: s1,
        uv: uv1,
        channel: 1,
    }, Val::Sample {
        sampler: s2,
        uv: uv2,
        channel: 2,
    }, Val::Leaf(Leaf::Const(bits))] = values
    {
        if s1 == sampler && uv1 == uv && s2 == sampler && uv2 == uv {
            return Some(textured_kernel(
                uv,
                sampler,
                ColorMod::SampleRgbConstAlpha(f32::from_bits(bits)),
            ));
        }
    }
    let mut sample = None;
    let mut all_sample = true;
    let mut all_scaled = true;
    let mut all_affine = true;
    let mut factors = [Leaf::Const(0); 4];
    let mut scales = [Leaf::Const(0); 4];
    let mut biases = [Leaf::Const(0); 4];
    let mut affine_fused = None;
    for (ch, value) in values.iter().enumerate() {
        match *value {
            Val::Sample {
                sampler,
                uv,
                channel,
            } if channel as usize == ch => {
                all_scaled = false;
                all_affine = false;
                sample = Some((sampler, uv));
            }
            Val::Scaled {
                sampler,
                uv,
                channel,
                factor,
            } if channel as usize == ch => {
                all_sample = false;
                all_affine = false;
                factors[ch] = factor;
                match sample {
                    Some((s, prev)) if (s, prev) != (sampler, uv) => return None,
                    _ => sample = Some((sampler, uv)),
                }
            }
            Val::Affine {
                sampler,
                uv,
                channel,
                scale,
                bias,
                fused,
            } if channel as usize == ch => {
                all_sample = false;
                all_scaled = false;
                scales[ch] = scale;
                biases[ch] = bias;
                match affine_fused {
                    Some(previous) if previous != fused => return None,
                    _ => affine_fused = Some(fused),
                }
                match sample {
                    Some((s, prev)) if (s, prev) != (sampler, uv) => return None,
                    _ => sample = Some((sampler, uv)),
                }
            }
            _ => return None,
        }
    }
    let (sampler, uv) = sample?;
    if all_sample {
        return Some(textured_kernel(uv, sampler, ColorMod::None));
    }
    if all_scaled {
        let color = color_mod_of(factors)?;
        return Some(textured_kernel(uv, sampler, color));
    }
    if all_affine {
        let fused = affine_fused?;
        let color = ColorMod::Affine {
            scale: scales,
            bias: biases,
            fused,
        };
        return Some(textured_kernel(uv, sampler, color));
    }
    None
}

// ---------------------------------------------------------------- micro tape
// A recognized body becomes a straight-line tape of fused SIMD micro-ops over 16 lanes.
// Every micro-op calls the same `Lane16` method the VM calls, so results are bit-identical.
// No bytecode dispatch, no mask stack, no register-file bounds checks.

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
const MAX_TAPE_OPS: usize = 122;
/// Most texture samples a tape may carry; covers the 23-tap UnrealBloom Gaussian blur.
const MAX_TAPE_SAMPLES: u8 = 24;
/// Largest window of literal constants a tape can address.
const MAX_TAPE_CONSTS: usize = 16;
/// Most outlined ops an unfused tape that needs the 32-temp dispatch may carry before the VM
/// is faster; keeps heavy vector shaders like MSDF UI on `fast_op::run`.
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
}

/// Where one IR register's value lives inside the tape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RVal {
    /// A temporary produced by the op that wrote this IR register.
    Temp(u16),
    Input(u16),
    Uniform(u16),
    /// Slot in the compact constant window.
    Const(u16),
    /// An operand the op does not read.
    Unused,
}

/// One recognized IR op before temporaries are assigned. Each operand keeps one source per
/// lane, so a multi-lane read may span different producers (e.g. `normalize(vec3(x, y, 1.0))`).
#[derive(Clone, Copy, Debug)]
struct RawOp {
    kind: u8,
    width: u8,
    dst: u16,
    lanes: u8,
    a: [RVal; 4],
    b: [RVal; 4],
    c: [RVal; 4],
    /// Accumulator lanes for `K_SAMPLE2D_MADD`, unused otherwise.
    d: [RVal; 4],
    /// Scalar UV offset sources for shifted sample ops, unused otherwise.
    du: RVal,
    dv: RVal,
    /// Sampler unit for sample ops or flags for fused ops.
    imm: u8,
}

impl RawOp {
    #[inline(always)]
    fn kind(&self) -> u8 {
        self.kind
    }

    #[inline(always)]
    fn dst(&self) -> u16 {
        self.dst
    }

    #[inline(always)]
    fn a(&self) -> [RVal; 4] {
        self.a
    }

    #[inline(always)]
    fn b(&self) -> [RVal; 4] {
        self.b
    }

    #[inline(always)]
    fn c(&self) -> [RVal; 4] {
        self.c
    }
}

/// Marks an operand the op does not read.
const NO_REG: u16 = u16::MAX;

fn src_of(regs: &[Option<RVal>], reg: u16) -> Option<RVal> {
    regs.get(reg as usize).copied().flatten()
}

/// Appends one micro-op, first binding its destination run to fresh temporaries.
#[allow(clippy::too_many_arguments)]
fn emit_op(
    raw: &mut Vec<RawOp>,
    regs: &mut [Option<RVal>],
    kind: u8,
    width: u8,
    dst: u16,
    lanes: u8,
    a: u16,
    b: u16,
    c: u16,
) -> Option<()> {
    let ol = operand_lanes(kind, width);
    let take = |r: u16, n: u8| -> Option<[RVal; 4]> {
        let mut out = [RVal::Unused; 4];
        if r == NO_REG {
            return Some(out);
        }
        for (k, slot) in out.iter_mut().enumerate().take(n as usize) {
            *slot = src_of(regs, r + k as u16)?;
        }
        Some(out)
    };
    let (av, bv, cv) = (take(a, ol[0])?, take(b, ol[1])?, take(c, ol[2])?);
    if raw.len() >= MAX_TAPE_OPS {
        return None;
    }
    for k in 0..lanes as u16 {
        *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Temp(dst + k));
    }
    raw.push(RawOp {
        kind,
        width,
        dst,
        lanes,
        a: av,
        b: bv,
        c: cv,
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    });
    Some(())
}

/// Number of consecutive operand lanes each operand of `kind` reads.
fn operand_lanes(kind: u8, width: u8) -> [u8; 4] {
    match kind {
        K_DOT3 => [3, 3, 0, 0],
        K_NORM3 => [3, 0, 0, 0],
        K_VADD | K_VSUB | K_VMUL | K_DIV | K_MAX | K_MIN => [width, width, 0, 0],
        K_VMULS => [width, 1, 0, 0],
        K_VFMADD => [width, width, width, 0],
        K_VFMADDS | K_VFMSUB_S => [width, 1, width, 0],
        K_VSELECT => [1, width, width, 0],
        K_SMOOTHSTEP | K_SMOOTHSTEP_PRE => [width, width, width, 0],
        K_VMIXS => [width, width, 1, 0],
        K_VCLAMPS => [width, 1, 1, 0],
        K_LOAD => [width, 0, 0, 0],
        K_SAMPLE2D | K_CMP | K_AND | K_DISCARD_CMP => [1, 1, 0, 0],
        K_SAMPLE2D_MULS => [1, 1, 1, 0],
        K_SAMPLE2D_MADD => [1, 1, 1, width],
        K_NORM3_BIN => [3, 3, 0, 0],
        K_DOT3_MAX => [3, 3, 1, 0],
        K_EXT => [width, 1, 0, 0],
        K_VMUL_ADD | K_VMUL_SUB | K_VMUL_MUL | K_VMUL_SUBR => [width, 1, 1, 0],
        K_SUB_DIV_CLAMP => [1, 1, 1, 0],
        K_LEN2 => [1, 1, 0, 0],
        K_DISCARD_IF => [1, 0, 0, 0],
        _ => [1, 1, 1, 0],
    }
}

/// Collects the temporaries one op reads, for the last-use pass.
fn raw_reads(op: &RawOp, out: &mut [u16; 16]) -> usize {
    let mut n = 0;
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, lanes) in [
        (&op.a(), ol[0]),
        (&op.b(), ol[1]),
        (&op.c(), ol[2]),
        (&op.d, ol[3]),
    ] {
        for &v in &vals[..lanes as usize] {
            if let RVal::Temp(r) = v {
                if n < out.len() {
                    out[n] = r;
                    n += 1;
                }
            }
        }
    }
    for v in [op.du, op.dv] {
        if let RVal::Temp(r) = v {
            if n < out.len() {
                out[n] = r;
                n += 1;
            }
        }
    }
    n
}

/// Encodes one operand, widening the varying and uniform coverage the caller must satisfy.
fn enc_src(v: RVal, lanes: u8, map: &[u8], inputs: &mut u8, uniforms: &mut u8) -> Option<u8> {
    match v {
        RVal::Temp(r) => {
            let p = *map.get(r as usize)?;
            if p == u8::MAX || usize::from(p) + usize::from(lanes) > MAX_TEMPS {
                return None;
            }
            Some((SRC_TEMP << 6) | p)
        }
        RVal::Input(slot) => {
            let top = slot.checked_add(u16::from(lanes) - 1)?;
            if top >= 64 {
                return None;
            }
            *inputs = (*inputs).max((top + 1) as u8);
            Some((SRC_INPUT << 6) | slot as u8)
        }
        RVal::Uniform(idx) => {
            let top = idx.checked_add(u16::from(lanes) - 1)?;
            if top >= 64 {
                return None;
            }
            *uniforms = (*uniforms).max((top + 1) as u8);
            Some((SRC_UNIFORM << 6) | idx as u8)
        }
        RVal::Const(slot) => {
            let top = usize::from(slot) + usize::from(lanes);
            (top <= MAX_TAPE_CONSTS).then_some((SRC_CONST << 6) | slot as u8)
        }
        RVal::Unused => Some(0),
    }
}

/// True when every lane of a multi-lane operand already sits in one addressable run.
fn run_is_contiguous(vals: &[RVal; 4], lanes: u8, map: &[u8]) -> Option<u8> {
    let lanes = lanes as usize;
    match vals[0] {
        RVal::Temp(base) => {
            let p = *map.get(base as usize)?;
            if p == u8::MAX || usize::from(p) + lanes > MAX_TEMPS {
                return None;
            }
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                let RVal::Temp(r) = v else { return None };
                if r != base + k as u16 || map.get(r as usize).copied() != Some(p + k as u8) {
                    return None;
                }
            }
            Some((SRC_TEMP << 6) | p)
        }
        RVal::Input(slot) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Input(slot + k as u16) {
                    return None;
                }
            }
            (slot as usize + lanes <= 64).then_some((SRC_INPUT << 6) | slot as u8)
        }
        RVal::Uniform(idx) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Uniform(idx + k as u16) {
                    return None;
                }
            }
            (idx as usize + lanes <= 64).then_some((SRC_UNIFORM << 6) | idx as u8)
        }
        RVal::Const(slot) => {
            for (k, &v) in vals.iter().enumerate().take(lanes).skip(1) {
                if v != RVal::Const(slot + k as u16) {
                    return None;
                }
            }
            (usize::from(slot) + lanes <= MAX_TAPE_CONSTS).then_some((SRC_CONST << 6) | slot as u8)
        }
        RVal::Unused => None,
    }
}

/// Bitmasks of the few non-temp sources a tape hoists into temp slots at its start.
struct Hoist {
    input: u64,
    uniform: u64,
    constant: u64,
    uniform_base: u8,
    constant_base: u8,
}

impl Hoist {
    const NONE: Self = Self {
        input: 0,
        uniform: 0,
        constant: 0,
        uniform_base: 0,
        constant_base: 0,
    };

    fn new(input: u64, uniform: u64, constant: u64) -> Self {
        let uniform_base = input.count_ones() as u8;
        let constant_base = uniform_base + uniform.count_ones() as u8;
        Self {
            input,
            uniform,
            constant,
            uniform_base,
            constant_base,
        }
    }

    fn slot(&self, v: RVal) -> Option<u8> {
        let (mask, idx, base) = match v {
            RVal::Input(s) if (s as usize) < 64 => (self.input, u32::from(s), 0),
            RVal::Uniform(i) if (i as usize) < 64 => {
                (self.uniform, u32::from(i), self.uniform_base)
            }
            RVal::Const(c) if (c as usize) < MAX_TAPE_CONSTS => {
                (self.constant, u32::from(c), self.constant_base)
            }
            _ => return None,
        };
        if mask & (1u64 << idx) == 0 {
            return None;
        }
        let below = mask & ((1u64 << idx) - 1);
        Some(base + below.count_ones() as u8)
    }

    fn encode(&self, vals: &[RVal; 4], lanes: u8) -> Option<u8> {
        let base = self.slot(vals[0])?;
        for (k, &v) in vals.iter().enumerate().take(lanes as usize).skip(1) {
            let want = match vals[0] {
                RVal::Input(s) => RVal::Input(s + k as u16),
                RVal::Uniform(i) => RVal::Uniform(i + k as u16),
                RVal::Const(c) => RVal::Const(c + k as u16),
                _ => return None,
            };
            if v != want || self.slot(want)? != base + k as u8 {
                return None;
            }
        }
        Some((SRC_TEMP << 6) | base)
    }
}

fn mark_source(v: RVal, input: &mut u64, uniform: &mut u64, constant: &mut u64) {
    match v {
        RVal::Input(s) if (s as usize) < 64 => *input |= 1u64 << s,
        RVal::Uniform(i) if (i as usize) < 64 => *uniform |= 1u64 << i,
        RVal::Const(c) if (c as usize) < MAX_TAPE_CONSTS => *constant |= 1u64 << c,
        _ => {}
    }
}

/// Scans raw ops for the source bitmasks and whether hoisting is worth its load ops.
#[inline(never)]
fn source_masks(raw: &[RawOp]) -> (u64, u64, u64, bool) {
    let (mut input, mut uniform, mut constant) = (0u64, 0u64, 0u64);
    let (mut any_uv, mut any_other) = (false, false);
    let mut reads = 0u32;
    for op in raw {
        let ol = operand_lanes(op.kind(), op.width);
        for (vals, lanes) in [
            (&op.a(), ol[0]),
            (&op.b(), ol[1]),
            (&op.c(), ol[2]),
            (&op.d, ol[3]),
        ] {
            for &v in &vals[..lanes as usize] {
                mark_source(v, &mut input, &mut uniform, &mut constant);
                if matches!(v, RVal::Input(_) | RVal::Uniform(_) | RVal::Const(_)) {
                    reads += 1;
                }
            }
        }
        for v in [op.du, op.dv] {
            mark_source(v, &mut input, &mut uniform, &mut constant);
            if matches!(v, RVal::Input(_) | RVal::Uniform(_) | RVal::Const(_)) {
                reads += 1;
            }
        }
        if matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) {
            if op.imm & UV_PATH_BIT != 0 {
                any_uv = true;
            }
        } else {
            any_other = true;
        }
    }
    // Sample-only tapes read uniforms and constants as cheap broadcasts, so hoisting them
    // into full temp registers costs more than it saves and disables the input UV fast path.
    // A tape that reads each source once pays a copy for every hoisted run and gains nothing.
    let distinct = input.count_ones() + uniform.count_ones() + u32::from(constant.count_ones());
    let skip_hoist = (any_uv && !any_other) || reads <= distinct;
    (input, uniform, constant, skip_hoist)
}

/// Appends one micro-op to the tape being built.
#[inline(always)]
fn push_op(tape: &mut MicroTape, op_len: &mut usize, op: MicroOp) -> Option<()> {
    if *op_len >= MAX_TAPE_OPS {
        return None;
    }
    tape.ops[*op_len] = op;
    *op_len += 1;
    Some(())
}

/// Encodes one scalar operand, using its hoisted temp slot when present.
fn enc_scalar(
    v: RVal,
    map: &[u8],
    hoist: &Hoist,
    inputs: &mut u8,
    uniforms: &mut u8,
) -> Option<u8> {
    if let Some(slot) = hoist.slot(v) {
        return Some((SRC_TEMP << 6) | slot);
    }
    enc_src(v, 1, map, inputs, uniforms)
}

/// Encodes a multi-lane operand, gathering lanes from different producers into one temp run.
#[allow(clippy::too_many_arguments)]
fn enc_run(
    vals: &[RVal; 4],
    lanes: u8,
    map: &[u8],
    hoist: &Hoist,
    inputs: &mut u8,
    uniforms: &mut u8,
    used: &mut u32,
    tape: &mut MicroTape,
    op_len: &mut usize,
) -> Option<u8> {
    if lanes == 0 {
        return Some(0);
    }
    if let Some(encoded) = hoist.encode(vals, lanes) {
        return Some(encoded);
    }
    if lanes == 1 {
        return enc_scalar(vals[0], map, hoist, inputs, uniforms);
    }
    if let Some(encoded) = run_is_contiguous(vals, lanes, map) {
        let top = match vals[0] {
            RVal::Input(slot) | RVal::Uniform(slot) => slot + u16::from(lanes) - 1,
            _ => 0,
        };
        match vals[0] {
            RVal::Input(_) => {
                if top >= 64 {
                    return None;
                }
                *inputs = (*inputs).max((top + 1) as u8);
            }
            RVal::Uniform(_) => {
                if top >= 64 {
                    return None;
                }
                *uniforms = (*uniforms).max((top + 1) as u8);
            }
            _ => {}
        }
        return Some(encoded);
    }
    let dst = alloc_run(*used, lanes)?;
    *used |= run_mask(dst, lanes);
    for (k, &v) in vals.iter().enumerate().take(lanes as usize) {
        let src = enc_scalar(v, map, hoist, inputs, uniforms)?;
        push_op(tape, op_len, MicroOp::new(K_MOV, dst + k as u8, src, 0, 0))?;
    }
    Some((SRC_TEMP << 6) | dst)
}

/// True when two half-open register runs share no register.
fn runs_disjoint(a: u16, an: u16, b: u16, bn: u16) -> bool {
    a + an <= b || b + bn <= a
}

/// True when a raw op after `start` or a tape output reads `reg` before redefining it.
fn reg_live_after(raw: &[RawOp], out_vals: &[RVal; 4], start: usize, reg: u16) -> bool {
    let mut reads = [0u16; 16];
    for op in &raw[start..] {
        let n = raw_reads(op, &mut reads);
        if reads[..n].contains(&reg) {
            return true;
        }
        if reg >= op.dst() && reg < op.dst() + u16::from(op.lanes) {
            return false;
        }
    }
    out_vals
        .iter()
        .any(|v| matches!(v, RVal::Temp(r) if *r == reg))
}

/// Fuses `Sample2D` plus a scalar weight mul/madd when the sample run dies at the consumer.
fn fuse_sample2d(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let sample = raw[i];
        let consumer = raw[i + 1];
        let madd = consumer.kind() == K_VFMADDS;
        let muls = consumer.kind() == K_VMULS;
        if sample.kind() != K_SAMPLE2D
            || sample.width != 4
            || sample.lanes != 4
            || sample.imm >= 8
            || !(madd || muls)
        {
            i += 1;
            continue;
        }
        let width = consumer.width;
        if width == 0 || width > 4 || consumer.lanes != width {
            i += 1;
            continue;
        }
        let wn = u16::from(width);
        let sbase = sample.dst();
        let dst = consumer.dst();
        let sample_lanes = (0..wn).all(|k| consumer.a()[k as usize] == RVal::Temp(sbase + k));
        let dst_clear = runs_disjoint(dst, wn, sbase, 4);
        let weight_clear = !matches!(consumer.b()[0], RVal::Temp(r) if sbase <= r && r < sbase + 4);
        let sample_clear = (sbase..sbase + 4).all(|r| !reg_live_after(raw, out_vals, i + 2, r));
        let mut acc_ok = true;
        let mut acc_base = 0u16;
        if madd {
            match consumer.c()[0] {
                RVal::Temp(r) => acc_base = r,
                _ => acc_ok = false,
            }
            if acc_ok {
                acc_ok = (0..wn).all(|k| consumer.c()[k as usize] == RVal::Temp(acc_base + k));
            }
            if acc_ok {
                let same = acc_base == dst;
                let disjoint =
                    runs_disjoint(acc_base, wn, dst, wn) && runs_disjoint(acc_base, wn, sbase, 4);
                let acc_clear =
                    (acc_base..acc_base + wn).all(|r| !reg_live_after(raw, out_vals, i + 2, r));
                acc_ok = (same || disjoint) && acc_clear;
            }
        }
        if !(sample_lanes && dst_clear && weight_clear && sample_clear && acc_ok) {
            i += 1;
            continue;
        }
        let fused = RawOp {
            kind: if madd {
                K_SAMPLE2D_MADD
            } else {
                K_SAMPLE2D_MULS
            },
            width,
            dst,
            lanes: consumer.lanes,
            a: sample.a(),
            b: sample.b(),
            c: consumer.b(),
            d: if madd {
                consumer.c()
            } else {
                [RVal::Unused; 4]
            },
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: sample.imm,
        };
        raw[i] = fused;
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses `VADD`/`VSUB` + `Norm3` and `Dot3` + `Max` when the intermediate run dies.
fn fuse_lit_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        if matches!(first.kind(), K_VADD | K_VSUB)
            && first.width == 3
            && first.lanes == 3
            && second.kind() == K_NORM3
            && second.width == 3
            && second.lanes == 3
        {
            let lanes_ok = (0..3).all(|k| second.a()[k] == RVal::Temp(first.dst() + k as u16));
            let dead = (0..3).all(|r| !reg_live_after(raw, out_vals, i + 2, first.dst() + r));
            if lanes_ok && dead {
                raw[i] = RawOp {
                    kind: K_NORM3_BIN,
                    width: 3,
                    dst: second.dst(),
                    lanes: 3,
                    a: first.a(),
                    b: first.b(),
                    c: [RVal::Unused; 4],
                    d: [RVal::Unused; 4],
                    du: RVal::Unused,
                    dv: RVal::Unused,
                    imm: u8::from(first.kind() == K_VSUB),
                };
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        if first.kind() == K_DOT3
            && first.width == 3
            && first.lanes == 1
            && second.kind() == K_MAX
            && second.width == 1
            && second.lanes == 1
            && second.a()[0] == RVal::Temp(first.dst())
            && !matches!(second.b()[0], RVal::Temp(r) if r == first.dst())
            && !reg_live_after(raw, out_vals, i + 2, first.dst())
        {
            raw[i] = RawOp {
                kind: K_DOT3_MAX,
                width: 3,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: second.b(),
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            };
            raw.remove(i + 1);
            i += 1;
            continue;
        }
        i += 1;
    }
}

/// True when `vals[..lanes]` is the contiguous temporary run starting at `base`.
fn temp_run(vals: &[RVal; 4], lanes: u8, base: u16) -> bool {
    (0..lanes as usize).all(|k| vals[k] == RVal::Temp(base + k as u16))
}

/// Fuses `max(x, lo)` followed by `min(.., hi)` on the same lane run into one clamp when the
/// intermediate run dies.
fn fuse_clamp_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        let width = first.width;
        let ok = first.kind() == K_EXT
            && first.imm == EXT_VMAXS
            && width != 0
            && width <= 4
            && first.lanes == width
            && second.kind() == K_EXT
            && second.imm == EXT_VMINS
            && second.width == width
            && second.lanes == width
            && temp_run(&second.a(), width, first.dst())
            && runs_disjoint(
                first.dst(),
                u16::from(width),
                second.dst(),
                u16::from(width),
            )
            && !matches!(
                second.b()[0],
                RVal::Temp(r) if r >= first.dst() && r < first.dst() + u16::from(width)
            )
            && !run_live_after(raw, out_vals, i + 2, first.dst(), width);
        if !ok {
            i += 1;
            continue;
        }
        raw[i] = RawOp {
            kind: K_VCLAMPS,
            width,
            dst: second.dst(),
            lanes: width,
            a: first.a(),
            b: first.b(),
            c: second.b(),
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        };
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses a scalar `sin`/`cos` into the `mul` or `mul_add` that feeds it when the intermediate
/// dies, so the trigonometric op reads the product straight from registers.
fn fuse_sin_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut i = 0;
    while i + 1 < raw.len() {
        let first = raw[i];
        let second = raw[i + 1];
        let scalar = first.width == 1 && first.lanes == 1;
        let feeds = second.kind() == K_EXT
            && second.width == 1
            && second.lanes == 1
            && second.a()[0] == RVal::Temp(first.dst())
            && (first.dst() == second.dst() || !reg_live_after(raw, out_vals, i + 2, first.dst()));
        let trig = matches!(second.imm, EXT_SIN | EXT_COS);
        if !(scalar && feeds && trig) {
            i += 1;
            continue;
        }
        let fused = if first.kind() == K_MUL {
            RawOp {
                kind: K_EXT,
                width: 1,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: [RVal::Unused; 4],
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: if second.imm == EXT_SIN {
                    EXT_MUL_SIN
                } else {
                    EXT_MUL_COS
                },
            }
        } else if first.kind() == K_MULADD && second.imm == EXT_SIN {
            RawOp {
                kind: K_MULADD_SIN,
                width: 1,
                dst: second.dst(),
                lanes: 1,
                a: first.a(),
                b: first.b(),
                c: first.c(),
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            }
        } else {
            i += 1;
            continue;
        };
        raw[i] = fused;
        raw.remove(i + 1);
        i += 1;
    }
}

/// Fuses `(a * s) -/+ c`, `(a * s1) * s2`, `sqrt(y*y + x*x)` and `clamp((a - b) / c, 0, 1)`
/// when the intermediate results die at the last consumer.
fn fuse_chain_ops(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4], consts: &[f32; MAX_TAPE_CONSTS]) {
    let mut i = 0;
    while i < raw.len() {
        if i + 2 < raw.len() {
            let first = raw[i];
            let second = raw[i + 1];
            let third = raw[i + 2];
            if let Some(fused) = fuse_len2(first, second, third, raw, out_vals, i)
                .or_else(|| fuse_sub_div_clamp(first, second, third, raw, out_vals, i, consts))
            {
                raw[i] = fused;
                raw.remove(i + 1);
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        if i + 1 < raw.len() {
            let first = raw[i];
            let second = raw[i + 1];
            if let Some(fused) = fuse_vmul_pair(first, second, raw, out_vals, i) {
                raw[i] = fused;
                raw.remove(i + 1);
                i += 1;
                continue;
            }
        }
        i += 1;
    }
}

/// Fuses `sqrt(square(y) + square(x))` from a multiply, multiply-add and square root.
fn fuse_len2(
    first: RawOp,
    second: RawOp,
    third: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
) -> Option<RawOp> {
    if first.kind() != K_MUL
        || first.width != 1
        || first.lanes != 1
        || second.kind() != K_MULADD
        || second.width != 1
        || second.lanes != 1
        || third.kind() != K_SQRT
        || third.width != 1
        || third.lanes != 1
    {
        return None;
    }
    if first.a()[0] != first.b()[0]
        || second.a()[0] != second.b()[0]
        || second.c()[0] != RVal::Temp(first.dst())
        || third.a()[0] != RVal::Temp(second.dst())
    {
        return None;
    }
    let (x, y) = (first.a()[0], second.a()[0]);
    for v in [x, y] {
        if let RVal::Temp(r) = v {
            if r == first.dst() || r == second.dst() {
                return None;
            }
        }
    }
    let dst = third.dst();
    if first.dst() != dst && reg_live_after(raw, out_vals, i + 3, first.dst()) {
        return None;
    }
    if second.dst() != dst && reg_live_after(raw, out_vals, i + 3, second.dst()) {
        return None;
    }
    Some(RawOp {
        kind: K_LEN2,
        width: 1,
        dst,
        lanes: 1,
        a: [x, RVal::Unused, RVal::Unused, RVal::Unused],
        b: [y, RVal::Unused, RVal::Unused, RVal::Unused],
        c: [RVal::Unused; 4],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// Fuses `clamp((a - b) / c, 0, 1)` when the clamp bounds are literal `0.0` and `1.0`.
fn fuse_sub_div_clamp(
    first: RawOp,
    second: RawOp,
    third: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Option<RawOp> {
    if first.kind() != K_SUB
        || first.width != 1
        || first.lanes != 1
        || second.kind() != K_DIV
        || second.width != 1
        || second.lanes != 1
        || third.kind() != K_CLAMP
        || third.width != 1
        || third.lanes != 1
    {
        return None;
    }
    if second.a()[0] != RVal::Temp(first.dst()) || third.a()[0] != RVal::Temp(second.dst()) {
        return None;
    }
    let const_bits = |v: RVal| -> Option<u32> {
        match v {
            RVal::Const(slot) if usize::from(slot) < MAX_TAPE_CONSTS => {
                Some(consts[slot as usize].to_bits())
            }
            _ => None,
        }
    };
    if const_bits(third.b()[0]) != Some(0.0f32.to_bits())
        || const_bits(third.c()[0]) != Some(1.0f32.to_bits())
    {
        return None;
    }
    if matches!(second.b()[0], RVal::Temp(r) if r == first.dst()) {
        return None;
    }
    let dst = third.dst();
    if first.dst() != dst && reg_live_after(raw, out_vals, i + 3, first.dst()) {
        return None;
    }
    if second.dst() != dst && reg_live_after(raw, out_vals, i + 3, second.dst()) {
        return None;
    }
    Some(RawOp {
        kind: K_SUB_DIV_CLAMP,
        width: 1,
        dst,
        lanes: 1,
        a: [first.a()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        b: [first.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        c: [second.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// Fuses `VecBinS` multiply with a following scalar add/sub or multiply on the same lanes.
fn fuse_vmul_pair(
    first: RawOp,
    second: RawOp,
    raw: &[RawOp],
    out_vals: &[RVal; 4],
    i: usize,
) -> Option<RawOp> {
    if first.kind() != K_VMULS || first.width == 0 || first.width > 4 || first.lanes != first.width
    {
        return None;
    }
    let width = first.width;
    if second.width != width
        || second.lanes != width
        || !temp_run(&second.a(), width, first.dst())
        || !runs_disjoint(
            first.dst(),
            u16::from(width),
            second.dst(),
            u16::from(width),
        )
    {
        return None;
    }
    let kind = match second.kind() {
        K_EXT => match second.imm {
            EXT_VADDS => K_VMUL_ADD,
            EXT_VSUBS => K_VMUL_SUB,
            EXT_VSUBR => K_VMUL_SUBR,
            _ => return None,
        },
        K_VMULS => K_VMUL_MUL,
        _ => return None,
    };
    if matches!(second.b()[0], RVal::Temp(r) if r >= first.dst() && r < first.dst() + u16::from(width))
    {
        return None;
    }
    if run_live_after(raw, out_vals, i + 2, first.dst(), width) {
        return None;
    }
    Some(RawOp {
        kind,
        width,
        dst: second.dst(),
        lanes: width,
        a: first.a(),
        b: first.b(),
        c: [second.b()[0], RVal::Unused, RVal::Unused, RVal::Unused],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    })
}

/// True when a raw op writes `reg`.
fn op_writes(op: &RawOp, reg: u16) -> bool {
    reg >= op.dst() && reg < op.dst() + u16::from(op.lanes)
}

/// Index of the last op before `before` that writes `reg`.
fn last_write(raw: &[RawOp], before: usize, reg: u16) -> Option<usize> {
    (0..before).rev().find(|&i| op_writes(&raw[i], reg))
}

/// True when an op in `start..end` writes `reg`.
fn written_between(raw: &[RawOp], start: usize, end: usize, reg: u16) -> bool {
    raw[start..end].iter().any(|op| op_writes(op, reg))
}

/// Resolves a `Neg` temp source to its operand; `None` when it is not a plain negation.
fn neg_source(raw: &[RawOp], before: usize, v: RVal) -> Option<RVal> {
    let RVal::Temp(s) = v else { return None };
    let d = last_write(raw, before, s)?;
    let op = &raw[d];
    if op.kind() != K_NEG || op.width != 1 || op.lanes != 1 || op.dst() != s {
        return None;
    }
    let x = op.a()[0];
    if x == RVal::Unused || x == RVal::Temp(s) {
        return None;
    }
    if let RVal::Temp(r) = x {
        if written_between(raw, d + 1, before, r) {
            return None;
        }
    }
    Some(x)
}

#[derive(Clone, Copy)]
struct UvCoord {
    base: RVal,
    delta: RVal,
    sub: bool,
}

/// Resolves a sample coordinate to a base source plus an optional scalar offset.
fn resolve_uv_coord(raw: &[RawOp], i: usize, v: RVal) -> Option<UvCoord> {
    if v == RVal::Unused {
        return None;
    }
    let RVal::Temp(t) = v else {
        return Some(UvCoord {
            base: v,
            delta: RVal::Unused,
            sub: false,
        });
    };
    let plain = UvCoord {
        base: v,
        delta: RVal::Unused,
        sub: false,
    };
    let Some(d) = last_write(raw, i, t) else {
        return Some(plain);
    };
    let op = &raw[d];
    if op.kind() == K_NEG && op.width == 1 && op.lanes == 1 && op.dst() == t {
        return None;
    }
    if !matches!(op.kind(), K_ADD | K_SUB) || op.width != 1 || op.lanes != 1 || op.dst() != t {
        return Some(plain);
    }
    let base = op.a()[0];
    let mut delta = op.b()[0];
    if base == RVal::Unused
        || delta == RVal::Unused
        || base == RVal::Temp(t)
        || delta == RVal::Temp(t)
    {
        return None;
    }
    for operand in [base, delta] {
        if let RVal::Temp(r) = operand {
            if written_between(raw, d + 1, i, r) {
                return None;
            }
        }
    }
    let mut sub = op.kind() == K_SUB;
    if let Some(x) = neg_source(raw, i, delta) {
        if x == RVal::Temp(t) || x == RVal::Unused {
            return None;
        }
        if let RVal::Temp(r) = x {
            if written_between(raw, d + 1, i, r) {
                return None;
            }
        }
        delta = x;
        sub = !sub;
    }
    Some(UvCoord { base, delta, sub })
}

/// Resolves the `(u, v)` sample coordinates, fusing a 2-lane `VADD`/`VSUB` offset pair as
/// well as scalar offset ops.
#[inline(never)]
fn resolve_uv_pair(
    raw: &[RawOp],
    i: usize,
    u_src: RVal,
    v_src: RVal,
) -> Option<(UvCoord, UvCoord)> {
    if let (RVal::Temp(tu), RVal::Temp(tv)) = (u_src, v_src) {
        if tu != tv && (tu == tv.wrapping_add(1) || tv == tu.wrapping_add(1)) {
            let base_t = tu.min(tv);
            if let Some(d) = last_write(raw, i, base_t) {
                let op = raw[d];
                let vector = matches!(op.kind(), K_VADD | K_VSUB) && op.width == 2 && op.lanes == 2;
                if vector && op.dst() == base_t && last_write(raw, i, base_t + 1) == Some(d) {
                    let u_lane = if tu == base_t { 0 } else { 1 };
                    let v_lane = 1 - u_lane;
                    let mut coords = [UvCoord {
                        base: RVal::Unused,
                        delta: RVal::Unused,
                        sub: false,
                    }; 2];
                    for (lane, slot) in coords.iter_mut().enumerate() {
                        let base = op.a()[lane];
                        let mut delta = op.b()[lane];
                        if base == RVal::Unused || delta == RVal::Unused {
                            return None;
                        }
                        for operand in [base, delta] {
                            if let RVal::Temp(r) = operand {
                                if r == base_t || r == base_t + 1 {
                                    return None;
                                }
                                if written_between(raw, d + 1, i, r) {
                                    return None;
                                }
                            }
                        }
                        let mut sub = op.kind() == K_VSUB;
                        if let Some(x) = neg_source(raw, i, delta) {
                            if x == RVal::Unused {
                                return None;
                            }
                            if let RVal::Temp(r) = x {
                                if r == base_t || r == base_t + 1 {
                                    return None;
                                }
                                if written_between(raw, d + 1, i, r) {
                                    return None;
                                }
                            }
                            delta = x;
                            sub = !sub;
                        }
                        *slot = UvCoord { base, delta, sub };
                    }
                    return Some((coords[u_lane], coords[v_lane]));
                }
            }
        }
    }
    let u = resolve_uv_coord(raw, i, u_src)?;
    let v = resolve_uv_coord(raw, i, v_src)?;
    Some((u, v))
}

/// True when any lane of a run written at `base` is read after `start`.
fn run_live_after(raw: &[RawOp], out_vals: &[RVal; 4], start: usize, base: u16, lanes: u8) -> bool {
    (0..u16::from(lanes)).any(|k| reg_live_after(raw, out_vals, start, base + k))
}

/// Fuses scalar or 2-lane vector UV offset arithmetic into fused sample ops and drops dead
/// offset ops.
fn fuse_uv_offsets(raw: &mut Vec<RawOp>, out_vals: &[RVal; 4]) {
    let mut deltas: [RVal; MAX_UV_DELTAS] = [RVal::Unused; MAX_UV_DELTAS];
    let mut num_deltas = 0usize;
    let mut has_zero = false;
    let mut any_shifted = false;
    let mut resolved: Vec<(usize, UvCoord, UvCoord)> = Vec::new();
    for i in 0..raw.len() {
        let op = raw[i];
        let fused = matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD);
        if !fused || op.width == 0 || op.width > 4 || op.lanes != op.width {
            continue;
        }
        let Some((u, v)) = resolve_uv_pair(raw, i, op.a()[0], op.b()[0]) else {
            continue;
        };
        if u.delta != RVal::Unused || v.delta != RVal::Unused {
            any_shifted = true;
        }
        resolved.push((i, u, v));
    }
    if !any_shifted {
        return;
    }
    for (i, u, v) in resolved {
        if u.delta == RVal::Unused && v.delta == RVal::Unused {
            continue;
        }
        let mut need = 0usize;
        for delta in [u.delta, v.delta] {
            if delta != RVal::Unused && !deltas[..num_deltas].contains(&delta) {
                need += 1;
            }
        }
        let need_zero = (u.delta == RVal::Unused || v.delta == RVal::Unused) && !has_zero;
        if need_zero {
            need += 1;
        }
        if num_deltas + need > MAX_UV_DELTAS {
            continue;
        }
        for delta in [u.delta, v.delta] {
            if delta != RVal::Unused && !deltas[..num_deltas].contains(&delta) {
                deltas[num_deltas] = delta;
                num_deltas += 1;
            }
        }
        if need_zero {
            has_zero = true;
            num_deltas += 1;
        }
        raw[i].a[0] = u.base;
        raw[i].b[0] = v.base;
        raw[i].du = u.delta;
        raw[i].dv = v.delta;
        raw[i].imm |= UV_PATH_BIT;
        if u.delta != RVal::Unused && u.sub {
            raw[i].imm |= 8;
        }
        if v.delta != RVal::Unused && v.sub {
            raw[i].imm |= 16;
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = 0;
        while i < raw.len() {
            let op = raw[i];
            let scalar =
                matches!(op.kind(), K_ADD | K_SUB | K_NEG) && op.width == 1 && op.lanes == 1;
            let vector = matches!(op.kind(), K_VADD | K_VSUB) && op.width == 2 && op.lanes == 2;
            if (scalar || vector) && !run_live_after(raw, out_vals, i + 1, op.dst(), op.lanes) {
                raw.remove(i);
                changed = true;
            } else {
                i += 1;
            }
        }
    }
}

/// Marks each read whose value dies at its op.
#[inline(never)]
fn mark_dead_reads(raw: &[RawOp], num_regs: usize, out_vals: &[RVal; 4]) -> Vec<u16> {
    let mut next = vec![usize::MAX; num_regs];
    for v in out_vals {
        if let RVal::Temp(r) = v {
            if let Some(slot) = next.get_mut(*r as usize) {
                *slot = raw.len();
            }
        }
    }
    let mut dead = vec![0u16; raw.len()];
    let mut reads = [0u16; 16];
    for i in (0..raw.len()).rev() {
        let op = &raw[i];
        let n = raw_reads(op, &mut reads);
        for (bit, &r) in reads[..n].iter().enumerate() {
            if next.get(r as usize).copied() == Some(usize::MAX) {
                dead[i] |= 1 << bit;
            }
            if let Some(slot) = next.get_mut(r as usize) {
                *slot = i;
            }
        }
        for k in 0..op.lanes as u16 {
            let r = op.dst() + k;
            // An in-place op still reads the old value of a destination lane before writing it.
            if !reads[..n].contains(&r) {
                if let Some(slot) = next.get_mut(r as usize) {
                    *slot = usize::MAX;
                }
            }
        }
    }
    dead
}

/// Emits one K_LOAD per contiguous run of up to four set source bits.
#[inline(never)]
fn emit_hoist_group(
    tag: u8,
    mut mask: u64,
    tape: &mut MicroTape,
    op_len: &mut usize,
    next_slot: &mut u8,
) -> Option<()> {
    while mask != 0 {
        let start = mask.trailing_zeros() as usize;
        let run = (!(mask >> start)).trailing_zeros() as usize;
        let count = run.min(4);
        if tag == SRC_INPUT {
            tape.inputs = tape.inputs.max((start + count) as u8);
        } else if tag == SRC_UNIFORM {
            tape.uniforms = tape.uniforms.max((start + count) as u8);
        }
        let width_bits = (count as u8 - 1) & 3;
        push_op(
            tape,
            op_len,
            MicroOp::new(
                K_LOAD | (width_bits << 5),
                *next_slot,
                (tag << 6) | start as u8,
                0,
                0,
            ),
        )?;
        *next_slot += count as u8;
        mask &= !(((1u64 << count) - 1) << start);
    }
    Some(())
}

/// Emits the hoisted source load ops and returns the next free temp slot.
#[inline(never)]
fn emit_hoist_ops(tape: &mut MicroTape, op_len: &mut usize, hoist: &Hoist) -> Option<u8> {
    let mut next_slot = 0u8;
    emit_hoist_group(SRC_INPUT, hoist.input, tape, op_len, &mut next_slot)?;
    emit_hoist_group(SRC_UNIFORM, hoist.uniform, tape, op_len, &mut next_slot)?;
    emit_hoist_group(SRC_CONST, hoist.constant, tape, op_len, &mut next_slot)?;
    Some(next_slot)
}

/// Adds or finds one UV delta operand byte in the tape's compact table.
fn delta_slot(deltas: &mut [u8; MAX_UV_DELTAS], count: &mut usize, byte: u8) -> Option<u8> {
    for (i, &d) in deltas.iter().enumerate().take(*count) {
        if d == byte {
            return Some(i as u8);
        }
    }
    if *count >= MAX_UV_DELTAS {
        return None;
    }
    deltas[*count] = byte;
    let id = *count as u8;
    *count += 1;
    Some(id)
}

/// Encodes every raw op into `tape`, resolving operands through the temp map and hoist slots.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn encode_tape_ops(
    raw: &[RawOp],
    dead: &[u16],
    num_regs: usize,
    out_vals: [RVal; 4],
    hoist: &Hoist,
    tape: &mut MicroTape,
    op_len: &mut usize,
    used: &mut u32,
) -> Option<()> {
    let mut map = vec![u8::MAX; num_regs];
    let mut reads = [0u16; 16];
    let mut inputs = tape.inputs;
    let mut uniforms = tape.uniforms;
    let mut uv_count = 0usize;
    let mut delta_count = 0usize;
    for (i, op) in raw.iter().enumerate() {
        let lanes = operand_lanes(op.kind(), op.width);
        let high_load = if op.kind() == K_LOAD {
            match op.a()[0] {
                RVal::Uniform(idx) if idx >= 64 => Some((idx, op.width)),
                _ => None,
            }
        } else {
            None
        };
        let a = if let Some((idx, width)) = high_load {
            let top = idx.checked_add(u16::from(width) - 1)?;
            if top >= 255 {
                return None;
            }
            for k in 1..usize::from(width) {
                if op.a()[k] != RVal::Uniform(idx + k as u16) {
                    return None;
                }
            }
            uniforms = uniforms.max((top + 1) as u8);
            (SRC_UNIFORM << 6) | (idx & 63) as u8
        } else {
            enc_run(
                &op.a(),
                lanes[0],
                &map,
                hoist,
                &mut inputs,
                &mut uniforms,
                used,
                tape,
                op_len,
            )?
        };
        let b = enc_run(
            &op.b(),
            lanes[1],
            &map,
            hoist,
            &mut inputs,
            &mut uniforms,
            used,
            tape,
            op_len,
        )?;
        let c = enc_run(
            &op.c(),
            lanes[2],
            &map,
            hoist,
            &mut inputs,
            &mut uniforms,
            used,
            tape,
            op_len,
        )?;
        let fused_sample = matches!(op.kind(), K_SAMPLE2D_MADD | K_SAMPLE2D_MULS);
        let uv = fused_sample && op.imm & UV_PATH_BIT != 0;
        if uv {
            let mut coord = |delta: RVal, sub: bool| -> Option<u8> {
                let byte = if delta == RVal::Unused {
                    ZERO_DELTA_BYTE
                } else {
                    enc_scalar(delta, &map, hoist, &mut inputs, &mut uniforms)?
                };
                let id = delta_slot(&mut tape.uv_deltas, &mut delta_count, byte)?;
                Some(id | if delta != RVal::Unused && sub { 8 } else { 0 })
            };
            let un = coord(op.du, op.imm & 8 != 0)?;
            let vn = coord(op.dv, op.imm & 16 != 0)?;
            if uv_count >= MAX_TAPE_SAMPLES as usize {
                return None;
            }
            tape.uv_ops[uv_count] = un | (vn << 4);
            uv_count += 1;
        }
        let base = if op.kind() == K_SAMPLE2D_MADD {
            let acc = run_is_contiguous(&op.d, lanes[3], &map)?;
            if acc >= 64 {
                return None;
            }
            acc
        } else {
            alloc_run(*used, op.lanes)?
        };
        // Allocate before releasing, so a source never shares a run with its own result.
        for k in 0..op.lanes as u16 {
            if let Some(slot) = map.get_mut(op.dst() as usize + k as usize) {
                if *slot != u8::MAX {
                    *used &= !(1u32 << *slot);
                }
            }
        }
        let width_bits = op.width.saturating_sub(1) & 3;
        let c_byte = if let Some((idx, _)) = high_load {
            (idx >> 6) as u8
        } else if matches!(op.kind(), K_SAMPLE2D | K_DISCARD_CMP | K_CMP | K_EXT) {
            op.imm
        } else {
            c
        };
        let sub_bit = if op.kind() == K_NORM3_BIN && op.imm != 0 {
            1u8 << 7
        } else {
            0
        };
        let kind = op.kind() | (width_bits << 5) | if uv { 1u8 << 7 } else { 0 } | sub_bit;
        let dst_bits = if fused_sample {
            base | ((op.imm & 7) << 5)
        } else {
            base
        };
        push_op(tape, op_len, MicroOp::new(kind, dst_bits, a, b, c_byte))?;
        if !fused_sample {
            *used |= run_mask(base, op.lanes);
            for k in 0..op.lanes as u16 {
                *map.get_mut(op.dst() as usize + k as usize)? = base + k as u8;
            }
        }
        let n = raw_reads(op, &mut reads);
        for (bit, &r) in reads[..n].iter().enumerate() {
            if dead[i] & (1 << bit) == 0 {
                continue;
            }
            if let Some(slot) = map.get_mut(r as usize) {
                if *slot != u8::MAX {
                    *used &= !(1u32 << *slot);
                    *slot = u8::MAX;
                }
            }
        }
        if fused_sample {
            // Bind the result after releasing sources, which may share an IR register.
            *used |= run_mask(base, op.lanes);
            for k in 0..op.lanes as u16 {
                *map.get_mut(op.dst() as usize + k as usize)? = base + k as u8;
            }
        }
    }
    for (ch, value) in out_vals.into_iter().enumerate() {
        tape.out[ch] = enc_src(value, 1, &map, &mut inputs, &mut uniforms)?;
    }
    tape.inputs = inputs;
    tape.uniforms = uniforms;
    let mut max_temp = 1u8;
    let mut needs_scratch = false;
    let mut has_fused = false;
    let mut uses_aux = false;
    for op in &tape.ops[..*op_len] {
        let kind = op.kind() & 0x1f;
        let width = usize::from((op.kind() >> 5) & 3) + 1;
        let dst = op.dst() & (MAX_TEMPS as u8 - 1);
        let ext = kind == K_DOT3_MAX && op.kind() & 0x80 != 0;
        if ext
            && matches!(
                op.c(),
                EXT_DFDX | EXT_DFDY | EXT_FWIDTH | EXT_FRAG_X | EXT_FRAG_Y
            )
        {
            uses_aux = true;
        }
        let lanes = if ext {
            width as u8
        } else {
            match kind {
                K_DISCARD_IF | K_DISCARD_CMP => 0,
                K_DOT3 | K_DOT3_MAX => 1,
                K_NORM3 | K_NORM3_BIN => 3,
                K_SAMPLE2D => 4,
                K_SAMPLE2D_MADD | K_SAMPLE2D_MULS => width as u8,
                K_VADD | K_VSUB | K_VMUL | K_VMULS | K_VFMADD | K_VFMADDS | K_LOAD | K_DIV
                | K_MAX | K_MIN | K_SELECT | K_POW => width as u8,
                K_MUL => {
                    if op.kind() & 0x80 != 0 {
                        width as u8
                    } else {
                        1
                    }
                }
                _ => 1,
            }
        };
        if lanes > 0 {
            max_temp = max_temp.max(dst.saturating_add(lanes).min(MAX_TEMPS as u8));
        }
        if matches!(kind, K_SAMPLE2D_MADD | K_SAMPLE2D_MULS) {
            has_fused = true;
            if op.kind() & 0x80 != 0 || (op.a() < 64 && op.b() < 64) {
                needs_scratch = true;
            }
        }
    }
    // Fused sample ops reserve the last four temp slots, so a tape that cannot fit its
    // scratch lanes inside MAX_TEMPS stays on the VM.
    if needs_scratch && max_temp > (MAX_TEMPS - 4) as u8 {
        return None;
    }
    // Unfused tapes past 16 temps take the wide outlined dispatch; once they carry many
    // outlined ops the VM's packed fast path is faster, so keep them off the tape.
    if !has_fused && max_temp > 16 && *op_len > MAX_WIDE_UNFUSED_OPS {
        return None;
    }
    tape.len = *op_len as u8;
    tape.num_temps = max_temp;
    if needs_scratch {
        tape.flags |= FLAG_NEEDS_SCRATCH;
    }
    if has_fused {
        tape.flags |= FLAG_HAS_FUSED;
    }
    if uses_aux {
        tape.flags |= FLAG_USES_AUX;
    }
    tape.uv_delta_count = delta_count as u8;
    Some(())
}

/// Assigns temporaries to the raw ops and packs them into `tape`.
fn encode_tape(
    raw: &[RawOp],
    num_regs: usize,
    out_vals: [RVal; 4],
    tape: &mut MicroTape,
) -> Option<()> {
    let dead = mark_dead_reads(raw, num_regs, &out_vals);
    let (in_mask, un_mask, co_mask, skip_hoist) = source_masks(raw);
    let source_count = in_mask.count_ones() + un_mask.count_ones() + co_mask.count_ones();
    let hoist = if source_count > 0 && source_count <= 8 && !skip_hoist {
        Hoist::new(in_mask, un_mask, co_mask)
    } else {
        Hoist::NONE
    };
    let mut op_len = 0usize;
    let mut used: u32 = 0;
    if hoist.input != 0 || hoist.uniform != 0 || hoist.constant != 0 {
        let next_slot = emit_hoist_ops(tape, &mut op_len, &hoist)?;
        used = if next_slot >= 32 {
            u32::MAX
        } else {
            (1u32 << next_slot) - 1
        };
    }
    encode_tape_ops(
        raw,
        &dead,
        num_regs,
        out_vals,
        &hoist,
        tape,
        &mut op_len,
        &mut used,
    )
}

/// First run of `lanes` consecutive free temporaries.
fn alloc_run(used: u32, lanes: u8) -> Option<u8> {
    if lanes == 0 {
        return Some(0);
    }
    let lanes = lanes as usize;
    if lanes > MAX_TEMPS {
        return None;
    }
    (0..=MAX_TEMPS - lanes)
        .find(|&base| used & run_mask(base as u8, lanes as u8) == 0)
        .map(|base| base as u8)
}

fn run_mask(base: u8, lanes: u8) -> u32 {
    if lanes == 0 {
        0
    } else {
        ((1u32 << lanes) - 1) << base
    }
}

/// Appends one constant value to the compact window and returns its slot.
fn alloc_const(consts: &mut [f32; MAX_TAPE_CONSTS], next: &mut u8, value: f32) -> Option<u16> {
    let bits = value.to_bits();
    for (i, &v) in consts.iter().enumerate().take(usize::from(*next)) {
        if v.to_bits() == bits {
            return Some(i as u16);
        }
    }
    let slot = usize::from(*next);
    if slot >= MAX_TAPE_CONSTS {
        return None;
    }
    consts[slot] = value;
    *next += 1;
    Some(slot as u16)
}

/// Appends one non-control IR op to the raw tape.
fn emit_ir_op(
    op: &Op,
    fs: &CompiledShader,
    regs: &mut [Option<RVal>],
    raw: &mut Vec<RawOp>,
    consts: &mut [f32; MAX_TAPE_CONSTS],
    next_const: &mut u8,
    samples: &mut u8,
) -> Option<()> {
    match *op {
        Op::LoadInput { dst, slot } => *regs.get_mut(dst as usize)? = Some(RVal::Input(slot)),
        Op::VecLoadInput { dst, slot, count } => {
            for k in 0..count as u16 {
                *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Input(slot + k));
            }
        }
        Op::LoadConst { dst, idx } => {
            let bits = *fs.const_pool.get(idx as usize)?;
            let slot = alloc_const(consts, next_const, f32::from_bits(bits))?;
            *regs.get_mut(dst as usize)? = Some(RVal::Const(slot));
        }
        Op::Mov { dst, src } => {
            let v = src_of(regs, src)?;
            *regs.get_mut(dst as usize)? = Some(v);
        }
        Op::VecMov { count, dst, src } => {
            for k in 0..count as u16 {
                let v = src_of(regs, src + k)?;
                *regs.get_mut(dst as usize + k as usize)? = Some(v);
            }
        }
        Op::Neg { dst, src } => {
            emit_op(raw, regs, K_NEG, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Not { dst, src } => {
            emit_op(raw, regs, K_NOT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Add { dst, a, b } => {
            emit_op(raw, regs, K_ADD, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Sub { dst, a, b } => {
            emit_op(raw, regs, K_SUB, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Mul { dst, a, b } => {
            emit_op(raw, regs, K_MUL, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Div { dst, a, b } => {
            emit_op(raw, regs, K_DIV, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::MulAdd { dst, a, b, c } => {
            emit_op(raw, regs, K_MULADD, 1, dst, 1, a, b, c)?;
        }
        Op::Max { dst, a, b } => {
            emit_op(raw, regs, K_MAX, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Min { dst, a, b } => {
            emit_op(raw, regs, K_MIN, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Gt { dst, a, b }
        | Op::Lt { dst, a, b }
        | Op::Le { dst, a, b }
        | Op::Ge { dst, a, b }
        | Op::Eq { dst, a, b }
        | Op::Ne { dst, a, b } => {
            emit_op(raw, regs, K_CMP, 1, dst, 1, a, b, NO_REG)?;
            let code = match *op {
                Op::Gt { .. } => CmpOp::Gt as u8,
                Op::Lt { .. } => CmpOp::Lt as u8,
                Op::Le { .. } => CmpOp::Le as u8,
                Op::Ge { .. } => CmpOp::Ge as u8,
                Op::Eq { .. } => CmpOp::Eq as u8,
                _ => CmpOp::Ne as u8,
            };
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::And { dst, a, b } => {
            emit_op(raw, regs, K_AND, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Select { dst, cond, t, f } => {
            emit_op(raw, regs, K_SELECT, 1, dst, 1, cond, t, f)?;
        }
        Op::Clamp { dst, x, lo, hi } => {
            emit_op(raw, regs, K_CLAMP, 1, dst, 1, x, lo, hi)?;
        }
        Op::Pow { dst, a, b } => {
            emit_op(raw, regs, K_POW, 1, dst, 1, a, b, NO_REG)?;
        }
        Op::Sqrt { dst, src } => {
            emit_op(raw, regs, K_SQRT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Rsqrt { dst, src } => {
            emit_op(raw, regs, K_RSQRT, 1, dst, 1, src, NO_REG, NO_REG)?;
        }
        Op::Floor { dst, src }
        | Op::Fract { dst, src }
        | Op::Exp { dst, src }
        | Op::Exp2 { dst, src }
        | Op::Log { dst, src }
        | Op::Log2 { dst, src } => {
            let code = match *op {
                Op::Floor { .. } => EXT_FLOOR,
                Op::Fract { .. } => EXT_FRACT,
                Op::Exp { .. } => EXT_EXP,
                Op::Exp2 { .. } => EXT_EXP2,
                Op::Log { .. } => EXT_LOG,
                _ => EXT_LOG2,
            };
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::Dot3 { dst, a, b } => {
            emit_op(raw, regs, K_DOT3, 3, dst, 1, a, b, NO_REG)?;
        }
        Op::Norm3 { dst, src } => {
            emit_op(raw, regs, K_NORM3, 3, dst, 3, src, NO_REG, NO_REG)?;
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => {
            let kind = match op {
                VecBinOp::Add => K_VADD,
                VecBinOp::Sub => K_VSUB,
                VecBinOp::Mul => K_VMUL,
                VecBinOp::Div => K_DIV,
                VecBinOp::Min => K_MIN,
                VecBinOp::Max => K_MAX,
                _ => return None,
            };
            emit_op(raw, regs, kind, count, dst, count, a, b, NO_REG)?;
        }
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => {
            let code = match op {
                VecBinOp::Mul => {
                    emit_op(raw, regs, K_VMULS, count, dst, count, a, s, NO_REG)?;
                    return Some(());
                }
                VecBinOp::Add => EXT_VADDS,
                VecBinOp::Sub => EXT_VSUBS,
                VecBinOp::SubR => EXT_VSUBR,
                VecBinOp::Min => EXT_VMINS,
                VecBinOp::Max => EXT_VMAXS,
                VecBinOp::Div => EXT_VDIVS,
                VecBinOp::DivR => EXT_VDIVR,
                VecBinOp::Step => EXT_VSTEPS,
                VecBinOp::StepR => EXT_VSTEPR,
            };
            emit_op(raw, regs, K_EXT, count, dst, count, a, s, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => {
            let code = match op {
                VecUnOp::Neg => EXT_VNEG,
                VecUnOp::Abs => EXT_VABS,
                VecUnOp::Sqrt => EXT_VSQRT,
                VecUnOp::Floor => EXT_VFLOOR,
                VecUnOp::Fract => EXT_VFRACT,
                VecUnOp::Exp => EXT_VEXP,
                VecUnOp::Exp2 => EXT_VEXP2,
                VecUnOp::Sin => EXT_VSIN,
                VecUnOp::Cos => EXT_VCOS,
            };
            emit_op(raw, regs, K_EXT, count, dst, count, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::VecSelect {
            count,
            dst,
            cond,
            t,
            f,
        } => {
            emit_op(raw, regs, K_VSELECT, count, dst, count, cond, t, f)?;
        }
        Op::VecFmsubS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            emit_op(raw, regs, K_VFMSUB_S, count, dst, count, a, s, c)?;
        }
        Op::VecMixS {
            dst,
            a,
            b,
            t,
            count,
        } => {
            emit_op(raw, regs, K_VMIXS, count, dst, count, a, b, t)?;
        }
        Op::VecClampS {
            dst,
            src,
            lo,
            hi,
            count,
        } => {
            emit_op(raw, regs, K_VCLAMPS, count, dst, count, src, lo, hi)?;
        }
        Op::Smoothstep {
            dst,
            x,
            e0,
            e1,
            count,
            flags,
        } => {
            let fixed_x = flags & 0b100 != 0;
            let fixed_e0 = flags & 0b1 != 0;
            let fixed_e1 = flags & 0b10 != 0;
            let mut av = [RVal::Unused; 4];
            let mut bv = [RVal::Unused; 4];
            let mut cv = [RVal::Unused; 4];
            for k in 0..count as u16 {
                let lane = k as usize;
                av[lane] = if fixed_x {
                    src_of(regs, x)?
                } else {
                    src_of(regs, x.checked_add(k)?)?
                };
                bv[lane] = if fixed_e0 {
                    src_of(regs, e0)?
                } else {
                    src_of(regs, e0.checked_add(k)?)?
                };
                cv[lane] = if fixed_e1 {
                    src_of(regs, e1)?
                } else {
                    src_of(regs, e1.checked_add(k)?)?
                };
            }
            if raw.len() >= MAX_TAPE_OPS {
                return None;
            }
            for k in 0..u16::from(count) {
                *regs.get_mut(dst as usize + k as usize)? = Some(RVal::Temp(dst + k));
            }
            let kind = if flags & 0b1000 != 0 {
                K_SMOOTHSTEP_PRE
            } else {
                K_SMOOTHSTEP
            };
            raw.push(RawOp {
                kind,
                width: count,
                dst,
                lanes: count,
                a: av,
                b: bv,
                c: cv,
                d: [RVal::Unused; 4],
                du: RVal::Unused,
                dv: RVal::Unused,
                imm: 0,
            });
        }
        Op::LoadBuiltin { dst, id } => {
            let code = match id {
                builtin_id::FRAG_COORD_X => EXT_FRAG_X,
                builtin_id::FRAG_COORD_Y => EXT_FRAG_Y,
                _ => return None,
            };
            emit_op(raw, regs, K_EXT, 1, dst, 1, NO_REG, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = code;
            }
        }
        Op::Sin { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_SIN;
            }
        }
        Op::Cos { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_COS;
            }
        }
        Op::Abs { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_ABS;
            }
        }
        Op::DfDx { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_DFDX;
            }
        }
        Op::DfDy { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_DFDY;
            }
        }
        Op::Fwidth { dst, src } => {
            emit_op(raw, regs, K_EXT, 1, dst, 1, src, NO_REG, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = EXT_FWIDTH;
            }
        }
        Op::VecFmadd {
            count,
            dst,
            a,
            b,
            c,
        } => {
            emit_op(raw, regs, K_VFMADD, count, dst, count, a, b, c)?;
        }
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        } => {
            emit_op(raw, regs, K_VFMADDS, count, dst, count, a, s, c)?;
        }
        Op::Sample2D { dst, sampler, u, v } => {
            *samples += 1;
            emit_op(raw, regs, K_SAMPLE2D, 4, dst, 4, u, v, NO_REG)?;
            if let Some(last) = raw.last_mut() {
                last.imm = sampler;
            }
        }
        _ => return None,
    }
    Some(())
}

/// Rewrites setup operands through `map` and gives each setup output a fresh register id, so
/// body writes cannot alias it and setup ops can be scheduled just before their first use.
fn rename_setup_outputs(
    setup: &mut [RawOp],
    regs: &mut [Option<RVal>],
    num_regs: &mut usize,
) -> Option<()> {
    let base_regs = regs.len();
    let mut map = vec![u16::MAX; base_regs];
    for op in setup.iter_mut() {
        let ol = operand_lanes(op.kind(), op.width);
        for (vals, n) in [
            (&mut op.a, ol[0]),
            (&mut op.b, ol[1]),
            (&mut op.c, ol[2]),
            (&mut op.d, ol[3]),
        ] {
            for v in vals.iter_mut().take(n as usize) {
                remap_setup_val(v, &map);
            }
        }
        remap_setup_val(&mut op.du, &map);
        remap_setup_val(&mut op.dv, &map);
        let lanes = usize::from(op.lanes);
        if lanes == 0 {
            continue;
        }
        let fresh = *num_regs;
        let end = fresh.checked_add(lanes)?;
        if end > usize::from(u16::MAX) + 1 {
            return None;
        }
        let fresh16 = u16::try_from(fresh).ok()?;
        let dst = usize::from(op.dst);
        if dst.checked_add(lanes)? > map.len() {
            return None;
        }
        for k in 0..lanes {
            map[dst + k] = fresh16 + k as u16;
        }
        op.dst = fresh16;
        *num_regs = end;
    }
    for slot in regs.iter_mut() {
        if let Some(RVal::Temp(r)) = *slot {
            if let Some(&fresh) = map.get(r as usize) {
                if fresh != u16::MAX {
                    *slot = Some(RVal::Temp(fresh));
                }
            }
        }
    }
    Some(())
}

fn remap_setup_val(v: &mut RVal, map: &[u16]) {
    if let RVal::Temp(r) = *v {
        if let Some(&fresh) = map.get(r as usize) {
            if fresh != u16::MAX {
                *v = RVal::Temp(fresh);
            }
        }
    }
}

fn note_setup_use(reg: u16, base_regs: usize, owner: &[usize], anchor: &mut [usize], at: usize) {
    let Some(&i) = (reg as usize)
        .checked_sub(base_regs)
        .and_then(|x| owner.get(x))
    else {
        return;
    };
    if i < anchor.len() && at < anchor[i] {
        anchor[i] = at;
    }
}

/// Schedules setup ops just before the body op that first needs them, shrinking their live
/// ranges so a 23-tap blur fits the fixed 32-temp tape file.
fn interleave_setup_ops(
    setup: Vec<RawOp>,
    body: Vec<RawOp>,
    out_vals: &[RVal; 4],
    base_regs: usize,
    num_regs: usize,
) -> Vec<RawOp> {
    if setup.is_empty() {
        return body;
    }
    let span = num_regs.saturating_sub(base_regs);
    let mut owner = vec![usize::MAX; span];
    for (i, op) in setup.iter().enumerate() {
        let dst = op.dst() as usize;
        for k in 0..usize::from(op.lanes) {
            let r = dst + k;
            if let Some(slot) = r.checked_sub(base_regs).and_then(|x| owner.get_mut(x)) {
                *slot = i;
            }
        }
    }
    let mut anchor = vec![usize::MAX; setup.len()];
    let mut reads = [0u16; 16];
    for (j, op) in body.iter().enumerate() {
        let n = raw_reads(op, &mut reads);
        for &r in &reads[..n] {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, j);
            }
        }
    }
    for v in out_vals {
        if let RVal::Temp(r) = *v {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, body.len());
            }
        }
    }
    for i in (0..setup.len()).rev() {
        let at = anchor[i];
        if at == usize::MAX {
            continue;
        }
        let n = raw_reads(&setup[i], &mut reads);
        for &r in &reads[..n] {
            if (r as usize) >= base_regs {
                note_setup_use(r, base_regs, &owner, &mut anchor, at);
            }
        }
    }
    let mut out = Vec::with_capacity(setup.len() + body.len());
    for j in 0..=body.len() {
        for (i, op) in setup.iter().enumerate() {
            if anchor[i] == j {
                out.push(*op);
            }
        }
        if j < body.len() {
            out.push(body[j]);
        }
    }
    out
}

fn each_operand_mut(op: &mut RawOp, mut f: impl FnMut(&mut RVal)) {
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, n) in [
        (&mut op.a, ol[0]),
        (&mut op.b, ol[1]),
        (&mut op.c, ol[2]),
        (&mut op.d, ol[3]),
    ] {
        for v in vals.iter_mut().take(n as usize) {
            f(v);
        }
    }
    f(&mut op.du);
    f(&mut op.dv);
}

fn visit_operands(op: &RawOp, mut f: impl FnMut(RVal)) {
    let ol = operand_lanes(op.kind(), op.width);
    for (vals, n) in [
        (op.a(), ol[0]),
        (op.b(), ol[1]),
        (op.c(), ol[2]),
        (op.d, ol[3]),
    ] {
        for &v in vals.iter().take(n as usize) {
            f(v);
        }
    }
    f(op.du);
    f(op.dv);
}

/// Moves uniforms at slots past the six-bit operand field into leading `K_LOAD` ops, whose
/// `c` byte carries the high slot bits, so unused `std140` blocks cannot block recognition.
fn remap_high_uniforms(
    raw: &mut Vec<RawOp>,
    out_vals: &mut [RVal; 4],
    num_regs: &mut usize,
) -> Option<()> {
    let mut highs: Vec<u16> = Vec::new();
    for op in raw.iter() {
        visit_operands(op, |v| {
            if let RVal::Uniform(idx) = v {
                if idx >= 64 {
                    highs.push(idx);
                }
            }
        });
    }
    for v in out_vals.iter() {
        if let RVal::Uniform(idx) = *v {
            if idx >= 64 {
                highs.push(idx);
            }
        }
    }
    if highs.is_empty() {
        return Some(());
    }
    highs.sort_unstable();
    highs.dedup();
    let mut mapping: Vec<(u16, u16)> = Vec::with_capacity(highs.len());
    let mut loads: Vec<RawOp> = Vec::new();
    let mut i = 0usize;
    while i < highs.len() {
        let start = highs[i];
        let mut len = 1usize;
        while i + len < highs.len() && len < 4 && highs[i + len] == start + len as u16 {
            len += 1;
        }
        if usize::from(start) + len > 255 {
            return None;
        }
        let fresh = *num_regs;
        let end = fresh.checked_add(len)?;
        if end > usize::from(u16::MAX) + 1 {
            return None;
        }
        let fresh16 = u16::try_from(fresh).ok()?;
        let mut a = [RVal::Unused; 4];
        for k in 0..len {
            let idx = start + k as u16;
            a[k] = RVal::Uniform(idx);
            mapping.push((idx, fresh16 + k as u16));
        }
        loads.push(RawOp {
            kind: K_LOAD,
            width: len as u8,
            dst: fresh16,
            lanes: len as u8,
            a,
            b: [RVal::Unused; 4],
            c: [RVal::Unused; 4],
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        });
        *num_regs = end;
        i += len;
    }
    let find = |idx: u16| -> Option<RVal> {
        mapping
            .binary_search_by_key(&idx, |&(old, _)| old)
            .ok()
            .map(|pos| RVal::Temp(mapping[pos].1))
    };
    for op in raw.iter_mut() {
        each_operand_mut(op, |v| {
            if let RVal::Uniform(idx) = *v {
                if idx >= 64 {
                    if let Some(replacement) = find(idx) {
                        *v = replacement;
                    }
                }
            }
        });
    }
    for v in out_vals.iter_mut() {
        if let RVal::Uniform(idx) = *v {
            if idx >= 64 {
                if let Some(replacement) = find(idx) {
                    *v = replacement;
                }
            }
        }
    }
    let mut merged = Vec::with_capacity(loads.len() + raw.len());
    merged.extend(loads);
    merged.append(raw);
    *raw = merged;
    Some(())
}

/// Recognizes a straight-line fragment body as a native micro tape. Anything the tape cannot
/// reproduce exactly returns `None`, so the VM keeps the shader.
fn recognize_tape(fs: &CompiledShader, allow_discard: bool) -> Option<NativeFragKernel> {
    let (ret, body) = match fs.ops.split_last() {
        Some((Op::ReturnVec4 { src }, body)) => (*src, body),
        _ => return None,
    };
    let mut consts = [0.0f32; MAX_TAPE_CONSTS];
    let mut next_const = 0u8;
    let mut regs: Vec<Option<RVal>> = vec![None; fs.num_regs];
    // Sorted register ids keep runs of adjacent literal registers adjacent in the window.
    let mut inits: Vec<(u16, f32)> = fs.const_inits.clone();
    inits.sort_by_key(|&(r, _)| r);
    for (r, value) in inits {
        let slot = alloc_const(&mut consts, &mut next_const, value)?;
        *regs.get_mut(r as usize)? = Some(RVal::Const(slot));
    }
    for &(r, idx) in &fs.uniform_inits {
        *regs.get_mut(r as usize)? = Some(RVal::Uniform(idx));
    }
    let mut setup_raw: Vec<RawOp> = Vec::new();
    let mut samples = 0u8;
    let mut discards = 0u8;
    for op in &fs.setup_ops {
        if is_control(op) {
            return None;
        }
        emit_ir_op(
            op,
            fs,
            &mut regs,
            &mut setup_raw,
            &mut consts,
            &mut next_const,
            &mut samples,
        )?;
    }
    let mut num_regs = fs.num_regs;
    rename_setup_outputs(&mut setup_raw, &mut regs, &mut num_regs)?;
    let mut raw: Vec<RawOp> = Vec::new();
    let mut pc = 0usize;
    while pc < body.len() {
        let op = &body[pc];
        if allow_discard && matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. }) {
            let is_discard = matches!(body.get(pc + 1), Some(Op::Discard))
                && matches!(body.get(pc + 2), Some(Op::MaskPop));
            if !is_discard {
                return None;
            }
            match *op {
                Op::MaskPush { cond, skip } if skip as usize == pc + 2 => {
                    emit_op(
                        &mut raw,
                        &mut regs,
                        K_DISCARD_IF,
                        1,
                        0,
                        0,
                        cond,
                        NO_REG,
                        NO_REG,
                    )?;
                }
                Op::IfCmp {
                    op: cmp,
                    a,
                    b,
                    skip,
                } if skip as usize == pc + 2 => {
                    emit_op(&mut raw, &mut regs, K_DISCARD_CMP, 1, 0, 0, a, b, NO_REG)?;
                    if let Some(last) = raw.last_mut() {
                        last.imm = cmp as u8;
                    }
                }
                _ => return None,
            }
            discards += 1;
            pc += 3;
            continue;
        }
        if is_control(op) {
            return None;
        }
        emit_ir_op(
            op,
            fs,
            &mut regs,
            &mut raw,
            &mut consts,
            &mut next_const,
            &mut samples,
        )?;
        pc += 1;
    }
    if samples > MAX_TAPE_SAMPLES {
        return None;
    }
    if setup_raw.len() + raw.len() > MAX_TAPE_OPS {
        return None;
    }
    let mut out_vals = [RVal::Unused; 4];
    for (ch, slot) in out_vals.iter_mut().enumerate() {
        *slot = src_of(&regs, ret.wrapping_add(ch as u16))?;
    }
    let body_len = raw.len();
    let mut raw = interleave_setup_ops(setup_raw, raw, &out_vals, fs.num_regs, num_regs);
    let live_setup = raw.len() - body_len;
    // The VM runs setup ops once per draw; a tape re-runs every live setup op per batch.
    // Reject tapes whose setup work is a large share of the body (e.g. uniform-heavy UBOs).
    if live_setup >= MIN_LIVE_SETUP_OPS
        && body_len >= MIN_SETUP_BODY_OPS
        && live_setup * SETUP_BODY_DIVISOR >= body_len
    {
        return None;
    }
    fuse_sample2d(&mut raw, &out_vals);
    fuse_uv_offsets(&mut raw, &out_vals);
    fuse_lit_ops(&mut raw, &out_vals);
    fuse_clamp_ops(&mut raw, &out_vals);
    fuse_chain_ops(&mut raw, &out_vals, &consts);
    fuse_sin_ops(&mut raw, &out_vals);
    remap_high_uniforms(&mut raw, &mut out_vals, &mut num_regs)?;
    let mut tape = MicroTape {
        ops: [MicroOp::NONE; MAX_TAPE_OPS],
        len: 0,
        consts,
        inputs: 0,
        uniforms: 0,
        discard: false,
        num_temps: 1,
        flags: 0,
        out: [0; 4],
        uv_deltas: [0; MAX_UV_DELTAS],
        uv_delta_count: 0,
        uv_ops: [0; MAX_TAPE_SAMPLES as usize],
    };
    encode_tape(&raw, num_regs, out_vals, &mut tape)?;
    tape.discard = discards > 0;
    if tape.discard && tape.uses_aux() {
        return None;
    }
    Some(NativeFragKernel::Micro(tape))
}

const CMP_LT: u8 = CmpOp::Lt as u8;
const CMP_LE: u8 = CmpOp::Le as u8;
const CMP_GT: u8 = CmpOp::Gt as u8;
const CMP_GE: u8 = CmpOp::Ge as u8;
const CMP_EQ: u8 = CmpOp::Eq as u8;

/// Converts a 16-lane mask into a 16-bit lane bitmask.
#[cfg(test)]
#[inline(always)]
fn lane16_bits(v: Lane16) -> u16 {
    let mut bits = 0u16;
    for q in 0..4 {
        bits |= (v.0[q & 3].bitmask() as u16) << (q * 4);
    }
    bits
}

/// Cold fallback for a missing input or uniform slot; `eval_tape` rejects those tapes first,
/// so this stays out of line to keep the operand load sequences compact.
#[cold]
#[inline(never)]
fn missing_lane(src: u8, off: usize) -> Lane16 {
    Lane16::splat_f32(f32::from_bits((src as u32) ^ (off as u32)))
}

/// Cold quad fallback for a missing input or uniform slot in the per-quad resolver.
#[cold]
#[inline(never)]
fn missing_quad(src: u8, off: usize, q: usize) -> Lane4 {
    Lane4::splat_f32(f32::from_bits((src as u32) ^ (off as u32) ^ (q as u32)))
}

/// Resolves one operand lane from a temporary file of runtime length `mask + 1`.
#[inline(always)]
fn lane_at_slice(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    if src < 64 {
        return regs[((src as usize) + off) & mask];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .copied()
            .unwrap_or_else(|| missing_lane(src, off)),
        SRC_UNIFORM => uniforms
            .get((src as usize & 63) + off)
            .map(|&v| Lane16::splat_f32(v))
            .unwrap_or_else(|| missing_lane(src, off)),
        _ => Lane16::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Resolves one quad of an operand lane from a runtime-length temporary file.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane_at_q_slice(
    src: u8,
    off: usize,
    q: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane4 {
    if src < 64 {
        return regs[((src as usize) + off) & mask].0[q & 3];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .map_or_else(|| missing_quad(src, off, q), |v| v.0[q & 3]),
        SRC_UNIFORM => uniforms
            .get((src as usize & 63) + off)
            .map_or_else(|| missing_quad(src, off, q), |&v| Lane4::splat_f32(v)),
        _ => Lane4::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// A resolved single-lane operand: a borrowed lane register or one splatted scalar quad.
#[derive(Clone, Copy)]
enum LaneSrc<'a> {
    Lane(&'a Lane16),
    Splat(Lane4),
}

/// Resolves one operand lane without copying a whole `Lane16` through the shadow stack.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane_src<'a>(
    src: u8,
    off: usize,
    regs: &'a [Lane16],
    mask: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> LaneSrc<'a> {
    if src < 64 {
        return LaneSrc::Lane(&regs[((src as usize) + off) & mask]);
    }
    match src >> 6 {
        SRC_INPUT => inputs.get((src as usize & 63) + off).map_or_else(
            || {
                LaneSrc::Splat(Lane4::splat_f32(f32::from_bits(
                    u32::from(src) ^ (off as u32),
                )))
            },
            LaneSrc::Lane,
        ),
        SRC_UNIFORM => LaneSrc::Splat(Lane4::splat_f32(
            uniforms
                .get((src as usize & 63) + off)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src) ^ (off as u32))),
        )),
        _ => LaneSrc::Splat(Lane4::splat_f32(
            consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)],
        )),
    }
}

/// Materializes the four quads of a resolved lane source so a quad loop branches once.
#[inline(always)]
fn quads_of(src: LaneSrc) -> [Lane4; 4] {
    match src {
        LaneSrc::Lane(v) => v.0,
        LaneSrc::Splat(s) => [s, s, s, s],
    }
}

/// Resolves one contiguous source run into a lane slice or a scalar slice.
enum Run<'a> {
    Lanes(&'a [Lane16]),
    Scalars(&'a [f32]),
}

/// Resolves a contiguous `width`-lane source run, borrowing temporary lanes from `head`/`tail`
/// around the destination run so the output can be written in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run<'a>(
    src: u8,
    width: usize,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> Option<Run<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            let end = base + width;
            if end <= dst {
                head.get(base..end).map(Run::Lanes)
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes..end - dst - dst_lanes)
                    .map(Run::Lanes)
            } else {
                None
            }
        }
        SRC_INPUT => inputs.get(base..base + width).map(Run::Lanes),
        SRC_UNIFORM => uniforms.get(base..base + width).map(Run::Scalars),
        _ => consts.get(base..base + width).map(Run::Scalars),
    }
}

/// A resolved one-lane source: a full lane register or a broadcast scalar.
#[derive(Clone, Copy)]
enum Run1<'a> {
    Lane(&'a Lane16),
    Scalar(f32),
}

impl Run1<'_> {
    #[inline(always)]
    fn lane16(self) -> Lane16 {
        match self {
            Self::Lane(v) => *v,
            Self::Scalar(v) => Lane16::splat_f32(v),
        }
    }

    #[inline(always)]
    fn quad(self, q: usize) -> Lane4 {
        match self {
            Self::Lane(v) => v.0[q],
            Self::Scalar(v) => Lane4::splat_f32(v),
        }
    }
}

/// A resolved three-lane source: three full lane registers or three broadcast scalars.
#[derive(Clone, Copy)]
enum Run3<'a> {
    Lanes(&'a [Lane16; 3]),
    Scalars(&'a [f32; 3]),
}

impl Run3<'_> {
    #[inline(always)]
    fn quad(self, q: usize) -> [Lane4; 3] {
        match self {
            Self::Lanes(s) => [s[0].0[q], s[1].0[q], s[2].0[q]],
            Self::Scalars(s) => [
                Lane4::splat_f32(s[0]),
                Lane4::splat_f32(s[1]),
                Lane4::splat_f32(s[2]),
            ],
        }
    }
}

/// Resolves a one-lane source run without bounds checks in its caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run1<'a>(
    src: u8,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Option<Run1<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            if base < dst {
                head.get(base).map(Run1::Lane)
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes).map(Run1::Lane)
            } else {
                None
            }
        }
        SRC_INPUT => inputs.get(base).map(Run1::Lane),
        SRC_UNIFORM => uniforms.get(base).map(|&v| Run1::Scalar(v)),
        _ => Some(Run1::Scalar(consts[base & (MAX_TAPE_CONSTS - 1)])),
    }
}

/// Resolves a three-lane source run without bounds checks in its caller.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn resolve_run3<'a>(
    src: u8,
    head: &'a [Lane16],
    tail: &'a [Lane16],
    dst: usize,
    dst_lanes: usize,
    inputs: &'a [Lane16],
    uniforms: &'a [f32],
    consts: &'a [f32; MAX_TAPE_CONSTS],
) -> Option<Run3<'a>> {
    let base = (src & 63) as usize;
    match src >> 6 {
        SRC_TEMP => {
            let end = base + 3;
            let slice = if end <= dst {
                head.get(base..end)?
            } else if base >= dst + dst_lanes {
                tail.get(base - dst - dst_lanes..end - dst - dst_lanes)?
            } else {
                return None;
            };
            <&[Lane16; 3]>::try_from(slice).ok().map(Run3::Lanes)
        }
        SRC_INPUT => {
            let slice = inputs.get(base..base + 3)?;
            <&[Lane16; 3]>::try_from(slice).ok().map(Run3::Lanes)
        }
        SRC_UNIFORM => {
            let slice = uniforms.get(base..base + 3)?;
            <&[f32; 3]>::try_from(slice).ok().map(Run3::Scalars)
        }
        _ => {
            let slice = consts.get(base..base + 3)?;
            <&[f32; 3]>::try_from(slice).ok().map(Run3::Scalars)
        }
    }
}

/// Loads a hoisted contiguous input, uniform or literal run into its temporary slots.
#[inline(never)]
fn tape_load(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let Some(out) = regs.get_mut(dst..dst + width) else {
        return false;
    };
    let base = usize::from(op.a() & 63) | (usize::from(op.c()) << 6);
    match op.a() >> 6 {
        SRC_INPUT => {
            let Some(src) = inputs.get(base..base + width) else {
                return false;
            };
            out.copy_from_slice(src);
        }
        SRC_UNIFORM => {
            let Some(src) = uniforms.get(base..base + width) else {
                return false;
            };
            for (slot, &v) in out.iter_mut().zip(src) {
                *slot = Lane16::splat_f32(v);
            }
        }
        _ => {
            for (k, slot) in out.iter_mut().enumerate() {
                *slot = Lane16::splat_f32(consts[(base + k) & (MAX_TAPE_CONSTS - 1)]);
            }
        }
    }
    true
}

/// Resolves one operand lane as a whole 16-lane register; scalar sources splat all four quads.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn lane16_src(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    if src < 64 {
        return regs[((src as usize) + off) & (MAX_TEMPS - 1)];
    }
    match src >> 6 {
        SRC_INPUT => inputs
            .get((src as usize & 63) + off)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src) ^ (off as u32)))),
        SRC_UNIFORM => Lane16::splat_f32(
            uniforms
                .get((src as usize & 63) + off)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src) ^ (off as u32))),
        ),
        _ => Lane16::splat_f32(consts[((src as usize) + off) & (MAX_TAPE_CONSTS - 1)]),
    }
}

/// Evaluates a scalar or vector lane op across the four quads of every lane in the run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vbin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let head = op.head_key();
    let width = usize::from(((head >> 5) & 3) as u8) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = usize::from((head >> 8) as u8) & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let kind = (head & 0x1f) as u8;
    let a = (head >> 16) as u8;
    let b = (head >> 24) as u8;
    for k in 0..width {
        let av = lane16_src(a, k, regs, inputs, uniforms, consts);
        let bv = lane16_src(b, k, regs, inputs, uniforms, consts);
        let out = &mut regs[(dst + k) & mask];
        *out = match kind {
            K_VADD | K_ADD => av.add(bv),
            K_VSUB | K_SUB => av.sub(bv),
            K_VMUL | K_MUL => av.mul(bv),
            K_DIV => av.div(bv),
            K_MAX => av.max(bv),
            K_MIN => av.min(bv),
            _ => return false,
        };
    }
    true
}

/// Evaluates one scalar binary lane op over all four quads without a width loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_scalar_bin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let head = op.head_key();
    if head & 0x60 != 0 {
        return false;
    }
    let kind = (head & 0x1f) as u8;
    let dst = usize::from((head >> 8) as u8) & (MAX_TEMPS - 1);
    let a = (head >> 16) as u8;
    let b = (head >> 24) as u8;
    let av = lane16_src(a, 0, regs, inputs, uniforms, consts);
    let bv = lane16_src(b, 0, regs, inputs, uniforms, consts);
    regs[dst] = match kind {
        K_ADD => av.add(bv),
        K_SUB => av.sub(bv),
        K_MUL => av.mul(bv),
        K_DIV => av.div(bv),
        K_MAX => av.max(bv),
        K_MIN => av.min(bv),
        _ => return false,
    };
    true
}

/// Evaluates `smoothstep` over a contiguous lane run, matching the VM's quad order.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_smoothstep(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let full = op.kind();
    let width = usize::from((full >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let precomputed = full & 0x1f == K_DIV;
    let zero = Lane4::splat_f32(0.0);
    let one = Lane4::splat_f32(1.0);
    let two = Lane4::splat_f32(2.0);
    let three = Lane4::splat_f32(3.0);
    for k in 0..width {
        let x = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let e0 = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let e1 = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            let num = x[q].sub(e0[q]);
            let raw = if precomputed {
                num.mul(e1[q])
            } else {
                num.div(e1[q].sub(e0[q]))
            };
            let t = raw.max(zero).min(one);
            out.0[q] = t.mul(t).mul(three.sub(two.mul(t)));
        }
    }
    true
}

/// Evaluates `min(max(src, lo), hi)` over a contiguous lane run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_clamp_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let lo = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let hi = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let src = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = src[q].max(lo[q]).min(hi[q]);
        }
    }
    true
}

/// Clamps one scalar lane to `[lo, hi]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_clamp(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    let x = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let lo = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let hi = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    let out = &mut regs[dst];
    for q in 0..4 {
        out.0[q] = x[q].max(lo[q]).min(hi[q]);
    }
    true
}

/// Evaluates a vector-times-scalar multiply (`VMULS`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vmuls(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out, tail) = rest.split_at_mut(width);
    let Some(a) = resolve_run(
        op.a(),
        width,
        head,
        tail,
        dst,
        width,
        inputs,
        uniforms,
        consts,
    ) else {
        return false;
    };
    let Some(s) = resolve_run1(op.b(), head, tail, dst, width, inputs, uniforms, consts) else {
        return false;
    };
    let factor = s.lane16();
    match a {
        Run::Lanes(xs) => {
            for (slot, x) in out.iter_mut().zip(xs) {
                *slot = x.mul(factor);
            }
        }
        Run::Scalars(xs) => {
            for (slot, &x) in out.iter_mut().zip(xs) {
                *slot = Lane16::splat_f32(x).mul(factor);
            }
        }
    }
    true
}

/// Evaluates a vector fused multiply-add with a scalar factor (`VFMADDS`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vfmadds(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let sub = op.kind() & 0x80 != 0;
    let s = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let c = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = if sub {
                a[q].mul_sub(s[q], c[q])
            } else {
                a[q].mul_add(s[q], c[q])
            };
        }
    }
    true
}

/// Evaluates `clamp((a - b) / c, 0, 1)` for one scalar lane.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sub_div_clamp(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let c = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    let zero = Lane4::zero();
    let one = Lane4::splat_f32(1.0);
    let out = &mut regs[dst];
    for q in 0..4 {
        out.0[q] = a[q].sub(b[q]).div(c[q]).max(zero).min(one);
    }
    true
}

/// Evaluates a fused multiply chain: `(a * s) +/- c`, `c - (a * s)` or `(a * s1) * s2`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vmul_chain(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let kind = op.kind() & 0x1f;
    let s1 = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let s2 = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            let product = a[q].mul(s1[q]);
            out.0[q] = match kind {
                K_VADD => product.add(s2[q]),
                K_VSUB => product.sub(s2[q]),
                K_VMUL => product.mul(s2[q]),
                _ => s2[q].sub(product),
            };
        }
    }
    true
}

/// Borrows `u`/`v` and the four output lanes straight out of `regs` when both inputs are
/// temporary registers outside the output window, so a sample writes in place.
fn sample_window(
    regs: &mut TapeRegs,
    dst: usize,
    u_src: u8,
    v_src: u8,
) -> Option<(&Lane16, &Lane16, &mut [Lane16; 4])> {
    let n = MAX_TEMPS;
    if u_src >> 6 != SRC_TEMP || v_src >> 6 != SRC_TEMP || dst + 4 > n {
        return None;
    }
    let u = u_src as usize & (MAX_TEMPS - 1);
    let v = v_src as usize & (MAX_TEMPS - 1);
    if u >= n || v >= n || (dst..dst + 4).contains(&u) || (dst..dst + 4).contains(&v) {
        return None;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (window, tail) = rest.split_at_mut(4);
    let out: &mut [Lane16; 4] = window.try_into().ok()?;
    let u_ref = if u < dst {
        head.get(u)?
    } else {
        tail.get(u - dst - 4)?
    };
    let v_ref = if v < dst {
        head.get(v)?
    } else {
        tail.get(v - dst - 4)?
    };
    Some((u_ref, v_ref, out))
}

/// Rare or call-heavy tape ops live in outlined helpers so the dispatch loop keeps few
/// `Lane16` values live across its arms.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) {
    let dst = op.dst() as usize & (MAX_TEMPS - 1);
    if let Some((u, v, out)) = sample_window(regs, dst, op.a(), op.b()) {
        samplers.sample_2d_16(op.c(), u, v, active, out);
        return;
    }
    tape_sample2d_slow(regs, dst, op, inputs, uniforms, consts, samplers, active);
}

/// Slow sample path for input, uniform, const or overlapping-destination operands.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_slow(
    regs: &mut TapeRegs,
    dst: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) {
    let mask = MAX_TEMPS - 1;
    let u = lane_at_slice(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let v = lane_at_slice(op.b(), 0, regs, mask, inputs, uniforms, consts);
    if let Some(out) = regs.get_mut(dst..dst + 4).and_then(|s| s.try_into().ok()) {
        samplers.sample_2d_16(op.c(), &u, &v, active, out);
        return;
    }
    tape_sample2d_wrapped(regs, dst, op, &u, &v, samplers, active);
}

/// Wraps the four sampled lanes across the end of a small temporary file.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_wrapped(
    regs: &mut TapeRegs,
    dst: usize,
    op: &MicroOp,
    u: &Lane16,
    v: &Lane16,
    samplers: &dyn TextureSampler,
    active: &Lane16,
) {
    let mask = MAX_TEMPS - 1;
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_2d_16(op.c(), u, v, active, &mut sampled);
    for k in 0..4 {
        regs[(dst + k) & mask] = sampled[k];
    }
}

/// Sampler slot packed into a fused sample op's `dst` bits 5-7.
fn fused_sampler(op: &MicroOp) -> u8 {
    op.dst() >> 5
}

/// Samples one fused tap on the resolved unit when the run has one, so a multi-tap shader
/// resolves the level, filter and wrap once instead of once per tap.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn sample_2d_16_with(
    unit: Option<&Fast2DUnit<'_>>,
    samplers: &dyn TextureSampler,
    sampler: u8,
    u: &Lane16,
    v: &Lane16,
    active: &Lane16,
    out: &mut [Lane16; 4],
) {
    match unit {
        Some(unit) => unit.sample_into(u, v, active, out),
        None => samplers.sample_2d_16(sampler, u, v, active, out),
    }
}

#[inline(always)]
fn fused_lane<const FMA: bool>(sample: Lane16, w: Lane16, acc: Lane16) -> Lane16 {
    if FMA {
        sample.mul_add(w, acc)
    } else {
        sample.mul(w)
    }
}

#[inline(always)]
fn fused_lane4<const FMA: bool>(sample: Lane4, w: Lane4, acc: Lane4) -> Lane4 {
    if FMA {
        sample.mul_add(w, acc)
    } else {
        sample.mul(w)
    }
}

/// Folds one sampled channel into its accumulator one quad at a time, so the weight and the
/// two channel values stay within eight XMM registers.
#[inline(always)]
fn fused_fold_channel<const FMA: bool>(
    regs: &mut TapeRegs,
    mask: usize,
    dst: usize,
    src: usize,
    w: &Lane16,
) {
    let d = dst & mask;
    let s = src & mask;
    let sample = regs[s];
    let acc = &mut regs[d];
    for q in 0..4 {
        acc.0[q] = fused_lane4::<FMA>(sample.0[q], w.0[q], acc.0[q]);
    }
}

/// Fused sample-plus-mul/madd hot path: samples into the four scratch lanes at the end
/// of `regs`, then folds the sampled channels into `dst` in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_fused<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (op.dst() as usize & 31) & mask;
    if op.a() < 64 && op.b() < 64 {
        let u = op.a() as usize & (MAX_TEMPS - 1);
        let v = op.b() as usize & (MAX_TEMPS - 1);
        let (before, out_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(out_slice).ok() else {
            return;
        };
        let (Some(u_ref), Some(v_ref)) = (before.get(u), before.get(v)) else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), u_ref, v_ref, active, out);
    } else if op.a() >> 6 == SRC_INPUT && op.b() >> 6 == SRC_INPUT {
        let Some(u_ref) = inputs.get((op.a() & 63) as usize) else {
            return;
        };
        let Some(v_ref) = inputs.get((op.b() & 63) as usize) else {
            return;
        };
        let (_, out_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(out_slice).ok() else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), u_ref, v_ref, active, out);
    } else {
        tape_sample2d_fused_slow::<FMA>(regs, op, inputs, uniforms, consts, samplers, active);
        return;
    }
    let w = scalar_lane(op.c(), regs, mask, inputs, uniforms, consts);
    fused_fold_channel::<FMA>(regs, mask, dst, scratch, &w);
    if width > 1 {
        fused_fold_channel::<FMA>(regs, mask, dst + 1, scratch + 1, &w);
    }
    if width > 2 {
        fused_fold_channel::<FMA>(regs, mask, dst + 2, scratch + 2, &w);
    }
    if width > 3 {
        fused_fold_channel::<FMA>(regs, mask, dst + 3, scratch + 3, &w);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_muls(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_fused::<false>(regs, op, inputs, uniforms, consts, samplers, active, unit);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_madd(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_fused::<true>(regs, op, inputs, uniforms, consts, samplers, active, unit);
}

/// Resolved scalar UV offsets for one tape evaluation.
struct UvDeltas {
    /// Raw scalar values for delta ids 0..MAX_UV_DELTAS-1; the no-delta entry holds -0.0.
    scalar: [f32; MAX_UV_DELTAS],
    /// Bit `i` set when delta slot `i` is a uniform, constant or the no-delta sentinel.
    scalar_mask: u8,
    /// True when every delta slot the tape uses is a uniform, constant or sentinel.
    all_scalar: bool,
}

/// Operand context shared by a tape's shifted-sample run.
struct RunCtx<'a, 'b> {
    deltas: UvDeltas,
    inputs: &'a [Lane16],
    consts: &'a [f32; MAX_TAPE_CONSTS],
    active: &'a Lane16,
    fast_unit: Option<(u8, Option<Fast2DUnit<'b>>)>,
}

impl UvDeltas {
    /// The no-delta table: every slot reads its operand instead of a resolved scalar.
    fn none() -> Self {
        Self {
            scalar: [0.0; MAX_UV_DELTAS],
            scalar_mask: 0,
            all_scalar: true,
        }
    }

    /// Resolves the tape's scalar UV offsets into `self`; outlined so the hot loop does not
    /// inline the eight-entry table walk.
    #[inline(never)]
    fn resolve_into(&mut self, tape: &MicroTape, uniforms: &[f32]) {
        let count = usize::from(tape.uv_delta_count).min(MAX_UV_DELTAS);
        for i in 0..count {
            let src = tape.uv_deltas[i];
            if src == ZERO_DELTA_BYTE {
                // Adding -0.0 is the bit-exact identity for finite, zero and infinite lanes.
                self.scalar[i] = -0.0;
                self.scalar_mask |= 1 << i;
                continue;
            }
            match src >> 6 {
                SRC_UNIFORM => {
                    self.scalar[i] = uniforms
                        .get((src & 63) as usize)
                        .copied()
                        .unwrap_or(f32::from_bits(u32::from(src)));
                    self.scalar_mask |= 1 << i;
                }
                SRC_CONST => {
                    self.scalar[i] = tape.consts[(src as usize) & (MAX_TAPE_CONSTS - 1)];
                    self.scalar_mask |= 1 << i;
                }
                _ => self.all_scalar = false,
            }
        }
    }
}

/// Applies one packed scalar offset nibble to a coordinate without branching on sign:
/// the sign bit flips the scalar sign and the no-delta entry holds -0.0 as the identity.
#[inline(always)]
fn apply_scalar_offset(base: Lane16, packed: u8, scalar: &[f32; MAX_UV_DELTAS]) -> Lane16 {
    let id = packed & 7;
    let sign = u32::from((packed >> 3) & 1) << 31;
    let off = Lane16::splat_f32(f32::from_bits(scalar[id as usize].to_bits() ^ sign));
    base.add(off)
}

/// Resolves one scalar coordinate source to a 16-lane value.
#[inline(always)]
fn uv_base(
    src: u8,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    let tag = src >> 6;
    if tag == SRC_INPUT {
        inputs
            .get((src & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src))))
    } else if tag == SRC_UNIFORM {
        Lane16::splat_f32(
            uniforms
                .get((src & 63) as usize)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        )
    } else if tag == SRC_CONST {
        Lane16::splat_f32(consts[(src as usize) & (MAX_TAPE_CONSTS - 1)])
    } else {
        regs[(src as usize) & mask]
    }
}

/// Resolves one scalar operand, checking constants and uniforms before inputs and temps.
#[inline(always)]
fn scalar_lane(
    src: u8,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> Lane16 {
    let tag = src >> 6;
    if tag == SRC_CONST {
        Lane16::splat_f32(consts[(src as usize) & (MAX_TAPE_CONSTS - 1)])
    } else if tag == SRC_UNIFORM {
        Lane16::splat_f32(
            uniforms
                .get((src & 63) as usize)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        )
    } else if tag == SRC_INPUT {
        inputs
            .get((src & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src))))
    } else {
        regs[(src as usize) & mask]
    }
}

/// Resolves one shifted UV coordinate: base plus or minus an optional scalar delta.
#[allow(clippy::too_many_arguments)]
fn uv_coord(
    src: u8,
    delta_id: u8,
    regs: &TapeRegs,
    mask: usize,
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    deltas: &UvDeltas,
) -> Lane16 {
    let base = uv_base(src, regs, mask, inputs, uniforms, &tape.consts);
    let id = delta_id & 7;
    if deltas.scalar_mask & (1 << id) != 0 {
        let off = Lane16::splat_f32(deltas.scalar[id as usize]);
        return if delta_id & 8 != 0 {
            base.sub(off)
        } else {
            base.add(off)
        };
    }
    let d = lane_at_slice(
        tape.uv_deltas[id as usize],
        0,
        regs,
        mask,
        inputs,
        uniforms,
        &tape.consts,
    );
    if delta_id & 8 != 0 {
        base.sub(d)
    } else {
        base.add(d)
    }
}

/// Fused shifted-sample hot path: resolves the offset UVs, samples into the scratch lanes,
/// then folds the sampled channels into `dst` in place.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_uv<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (op.dst() as usize & 31) & mask;
    let u: Lane16;
    let v: Lane16;
    if deltas.all_scalar && op.a() >> 6 == SRC_INPUT && op.b() >> 6 == SRC_INPUT {
        let u_base = inputs
            .get((op.a() & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(op.a()))));
        u = apply_scalar_offset(u_base, packed & 0x0f, &deltas.scalar);
        let v_base = inputs
            .get((op.b() & 63) as usize)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(op.b()))));
        v = apply_scalar_offset(v_base, packed >> 4, &deltas.scalar);
    } else {
        u = uv_coord(
            op.a(),
            packed & 0x0f,
            regs,
            mask,
            tape,
            inputs,
            uniforms,
            deltas,
        );
        v = uv_coord(
            op.b(),
            packed >> 4,
            regs,
            mask,
            tape,
            inputs,
            uniforms,
            deltas,
        );
    }
    {
        let (_, scratch_slice) = regs.split_at_mut(scratch);
        let Some(out) = <&mut [Lane16; 4]>::try_from(scratch_slice).ok() else {
            return;
        };
        sample_2d_16_with(unit, samplers, fused_sampler(op), &u, &v, active, out);
    }
    let w = scalar_lane(op.c(), regs, mask, inputs, uniforms, &tape.consts);
    fused_fold_channel::<FMA>(regs, mask, dst, scratch, &w);
    if width > 1 {
        fused_fold_channel::<FMA>(regs, mask, dst + 1, scratch + 1, &w);
    }
    if width > 2 {
        fused_fold_channel::<FMA>(regs, mask, dst + 2, scratch + 2, &w);
    }
    if width > 3 {
        fused_fold_channel::<FMA>(regs, mask, dst + 3, scratch + 3, &w);
    }
}

/// Cold fused-sample path for uniform, constant or mixed UV operands.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_fused_slow<const FMA: bool>(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    samplers: &dyn TextureSampler,
    active: &Lane16,
) {
    let mask = MAX_TEMPS - 1;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let dst = op.dst() as usize & mask;
    let u = lane_at_slice(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let v = lane_at_slice(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let w = lane_at_slice(op.c(), 0, regs, mask, inputs, uniforms, consts);
    let mut sampled = [Lane16::zero(); 4];
    samplers.sample_2d_16(fused_sampler(op), &u, &v, active, &mut sampled);
    for k in 0..width {
        let idx = (dst + k) & mask;
        let acc = regs[idx];
        regs[idx] = fused_lane::<FMA>(sampled[k], w, acc);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_muls_uv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_uv::<false>(
        regs, op, packed, inputs, uniforms, samplers, active, tape, deltas, unit,
    );
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sample2d_madd_uv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    packed: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    tape: &MicroTape,
    deltas: &UvDeltas,
    unit: Option<&Fast2DUnit<'_>>,
) {
    tape_sample2d_uv::<true>(
        regs, op, packed, inputs, uniforms, samplers, active, tape, deltas, unit,
    );
}

/// Folds one sampled lane into an accumulator lane with fused multiply-add.
#[inline(always)]
fn fold_channel_lane(acc: &mut Lane16, sample: &Lane16, w: &Lane16) {
    for q in 0..4 {
        acc.0[q] = sample.0[q].mul_add(w.0[q], acc.0[q]);
    }
}

/// Evaluates a run of shifted madd taps sharing one sampler, destination and base UV inputs,
/// hoisting the base coordinates and folding through disjoint accumulator and scratch slices.
#[inline(never)]
fn tape_sample2d_madd_uv_run(
    regs: &mut TapeRegs,
    ops: &[MicroOp],
    uv_ops: &[u8],
    run: &RunCtx<'_, '_>,
) -> usize {
    let Some(first) = ops.first() else { return 0 };
    let Some(unit) = run.fast_unit.as_ref().and_then(|(_, unit)| unit.as_ref()) else {
        return 0;
    };
    let inputs = run.inputs;
    let consts = run.consts;
    let active = run.active;
    let scalar = &run.deltas.scalar;
    let kind = first.kind();
    let width = usize::from((kind >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let scratch = MAX_TEMPS - 4;
    let dst = (first.dst() as usize & 31) & mask;
    let (head, tail) = regs.split_at_mut(scratch);
    let Ok(scratch_arr) = <&mut [Lane16; 4]>::try_from(tail) else {
        return 0;
    };
    let Some(acc) = head.get_mut(dst..dst + width) else {
        return 0;
    };
    let u_base = inputs
        .get((first.a() & 63) as usize)
        .copied()
        .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(first.a()))));
    let v_base = inputs
        .get((first.b() & 63) as usize)
        .copied()
        .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(first.b()))));
    let first_key = first.head_key();
    let mut used = 0usize;
    for (op, &packed) in ops.iter().zip(uv_ops) {
        if op.head_key() != first_key || op.c() < (SRC_CONST << 6) {
            break;
        }
        let u = apply_scalar_offset(u_base, packed & 0x0f, scalar);
        let v = apply_scalar_offset(v_base, packed >> 4, scalar);
        unit.sample_into(&u, &v, active, scratch_arr);
        let w = Lane16::splat_f32(consts[(op.c() as usize) & (MAX_TAPE_CONSTS - 1)]);
        fold_channel_lane(&mut acc[0], &scratch_arr[0], &w);
        if width > 1 {
            fold_channel_lane(&mut acc[1], &scratch_arr[1], &w);
        }
        if width > 2 {
            fold_channel_lane(&mut acc[2], &scratch_arr[2], &w);
        }
        if width > 3 {
            fold_channel_lane(&mut acc[3], &scratch_arr[3], &w);
        }
        used += 1;
    }
    used
}

/// Masks one comparison quad by the active lanes and returns its 4-bit lane mask.
#[inline(always)]
fn discard_bits(cond: Lane4, active: Lane4, all: bool) -> u16 {
    let masked = if all { cond } else { cond.and(active) };
    masked.bitmask() as u16
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_discard_if(
    regs: &TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    active: &Lane16,
    discard_mask: &mut u16,
) {
    let mask = MAX_TEMPS - 1;
    let cond = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let all = active.mask_all();
    let mut bits = 0u16;
    for q in 0..4 {
        bits |= discard_bits(cond[q], active.0[q], all) << (q * 4);
    }
    *discard_mask |= bits;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_discard_cmp(
    regs: &TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    active: &Lane16,
    discard_mask: &mut u16,
) {
    let mask = MAX_TEMPS - 1;
    let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let cond = match op.c() {
        CMP_LT => [a[0].lt(b[0]), a[1].lt(b[1]), a[2].lt(b[2]), a[3].lt(b[3])],
        CMP_LE => [a[0].le(b[0]), a[1].le(b[1]), a[2].le(b[2]), a[3].le(b[3])],
        CMP_GT => [a[0].gt(b[0]), a[1].gt(b[1]), a[2].gt(b[2]), a[3].gt(b[3])],
        CMP_GE => [a[0].ge(b[0]), a[1].ge(b[1]), a[2].ge(b[2]), a[3].ge(b[3])],
        CMP_EQ => [a[0].eq(b[0]), a[1].eq(b[1]), a[2].eq(b[2]), a[3].eq(b[3])],
        _ => [a[0].ne(b[0]), a[1].ne(b[1]), a[2].ne(b[2]), a[3].ne(b[3])],
    };
    let all = active.mask_all();
    let mut bits = 0u16;
    for q in 0..4 {
        bits |= discard_bits(cond[q], active.0[q], all) << (q * 4);
    }
    *discard_mask |= bits;
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_select(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let full = op.kind();
    let width = usize::from((full >> 5) & 3) + 1;
    let vector = full & 0x80 != 0;
    let cond = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    if !vector {
        let t = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
        let f = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
        for q in 0..4 {
            regs[dst].0[q] = Lane4::select(cond[q], t[q], f[q]);
        }
        return;
    }
    for k in 0..width {
        let t = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let f = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = Lane4::select(cond[q], t[q], f[q]);
        }
    }
}

/// Computes one quad of `pow`, outlined so only one quad's polynomial is live.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_pow_quad(
    regs: &mut TapeRegs,
    dst: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let a = lane_at_q_slice(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
    let b = lane_at_q_slice(op.b(), 0, q, regs, mask, inputs, uniforms, consts);
    regs[dst].0[q] = a.pow(b);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_pow(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let dst = op.dst() as usize & (MAX_TEMPS - 1);
    for q in 0..4 {
        tape_pow_quad(regs, dst, q, op, inputs, uniforms, consts);
    }
}

/// Evaluates `a + (b - a) * t` over a contiguous lane run.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_mix_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let t = quads_of(lane_src(op.c(), 0, regs, mask, inputs, uniforms, consts));
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let b = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = b[q].sub(a[q]).mul_add(t[q], a[q]);
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sqrt(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if op.kind() & 0x80 != 0 {
        let x = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
        let y = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[dst];
        for q in 0..4 {
            out.0[q] = y[q].mul_add(y[q], x[q].mul(x[q])).sqrt();
        }
        return;
    }
    let quads = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
    let out = &mut regs[dst];
    if op.kind() & 0x1f == K_SQRT {
        for q in 0..4 {
            out.0[q] = quads[q].sqrt();
        }
    } else {
        for q in 0..4 {
            out.0[q] = quads[q].rsqrt();
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_dot3(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 1 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(1);
    let Ok(out) = <&mut [Lane16; 1]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(op.a(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(op.b(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let mut quads = [Lane4::zero(); 4];
    for q in 0..4 {
        let av = a.quad(q);
        let bv = b.quad(q);
        quads[q] = av[0].mul(bv[0]).add(av[1].mul(bv[1])).add(av[2].mul(bv[2]));
    }
    out[0] = Lane16(quads);
    true
}

/// Normalizes one quad, matching the `Lane16` operation order bit for bit.
#[inline(always)]
fn norm3_quad(x: Lane4, y: Lane4, z: Lane4) -> (Lane4, Lane4, Lane4) {
    let d = x.mul(x).add(y.mul(y)).add(z.mul(z));
    let inv = d.max(Lane4::splat_f32(1e-8)).rsqrt();
    (x.mul(inv), y.mul(inv), z.mul(inv))
}

/// Normalizes two quads together so both square-root and divide chains are in flight.
#[inline(always)]
fn norm3_pair(a: [Lane4; 3], b: [Lane4; 3]) -> ([Lane4; 3], [Lane4; 3]) {
    let d0 = a[0].mul(a[0]).add(a[1].mul(a[1])).add(a[2].mul(a[2]));
    let d1 = b[0].mul(b[0]).add(b[1].mul(b[1])).add(b[2].mul(b[2]));
    let lim = Lane4::splat_f32(1e-8);
    let one = Lane4::splat_f32(1.0);
    let m0 = d0.max(lim);
    let m1 = d1.max(lim);
    let s0 = m0.sqrt();
    let s1 = m1.sqrt();
    let inv0 = one.div(s0);
    let inv1 = one.div(s1);
    (
        [a[0].mul(inv0), a[1].mul(inv0), a[2].mul(inv0)],
        [b[0].mul(inv1), b[1].mul(inv1), b[2].mul(inv1)],
    )
}

/// Writes two normalized quads into consecutive quad slots of `out`.
#[inline(always)]
fn norm3_store_pair(out: &mut [Lane16; 3], q: usize, a: [Lane4; 3], b: [Lane4; 3]) {
    out[0].0[q] = a[0];
    out[1].0[q] = a[1];
    out[2].0[q] = a[2];
    out[0].0[q + 1] = b[0];
    out[1].0[q + 1] = b[1];
    out[2].0[q + 1] = b[2];
}

/// Broadcasts one normalized quad into all four quad slots of `out`.
#[inline(always)]
fn norm3_store_all(out: &mut [Lane16; 3], n: [Lane4; 3]) {
    for q in 0..4 {
        out[0].0[q] = n[0];
        out[1].0[q] = n[1];
        out[2].0[q] = n[2];
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_norm3(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 3 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(3);
    let Ok(out) = <&mut [Lane16; 3]>::try_from(out_slice) else {
        return false;
    };
    let Some(src) = resolve_run3(op.a(), head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    match src {
        Run3::Lanes(s) => {
            let (n0, n1) = norm3_pair(
                [s[0].0[0], s[1].0[0], s[2].0[0]],
                [s[0].0[1], s[1].0[1], s[2].0[1]],
            );
            norm3_store_pair(out, 0, n0, n1);
            let (n2, n3) = norm3_pair(
                [s[0].0[2], s[1].0[2], s[2].0[2]],
                [s[0].0[3], s[1].0[3], s[2].0[3]],
            );
            norm3_store_pair(out, 2, n2, n3);
        }
        Run3::Scalars(s) => {
            let (nx, ny, nz) = norm3_quad(
                Lane4::splat_f32(s[0]),
                Lane4::splat_f32(s[1]),
                Lane4::splat_f32(s[2]),
            );
            norm3_store_all(out, [nx, ny, nz]);
        }
    }
    true
}

/// Resolves one operand's quads `q` and `q + 1` as three components, splatting scalar runs.
#[inline(always)]
fn run3_quad_pair(run: &Run3, q: usize) -> ([Lane4; 3], [Lane4; 3]) {
    match run {
        Run3::Lanes(s) => (
            [s[0].0[q], s[1].0[q], s[2].0[q]],
            [s[0].0[q + 1], s[1].0[q + 1], s[2].0[q + 1]],
        ),
        Run3::Scalars(s) => {
            let v = [
                Lane4::splat_f32(s[0]),
                Lane4::splat_f32(s[1]),
                Lane4::splat_f32(s[2]),
            ];
            (v, v)
        }
    }
}

/// Adds, normalizes and stores one pair of quads `q` and `q + 1` from two resolved runs.
#[inline(always)]
fn norm3_bin_pair(a: &Run3, b: &Run3, out: &mut [Lane16; 3], sign: Lane4, q: usize) {
    let (a0, a1) = run3_quad_pair(a, q);
    let (b0, b1) = run3_quad_pair(b, q);
    let (n0, n1) = norm3_pair(
        [
            a0[0].add(b0[0].xor(sign)),
            a0[1].add(b0[1].xor(sign)),
            a0[2].add(b0[2].xor(sign)),
        ],
        [
            a1[0].add(b1[0].xor(sign)),
            a1[1].add(b1[1].xor(sign)),
            a1[2].add(b1[2].xor(sign)),
        ],
    );
    norm3_store_pair(out, q, n0, n1);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_norm3_bin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let head = op.head_key();
    let mask = MAX_TEMPS - 1;
    let dst = usize::from((head >> 8) as u8) & mask;
    let a_src = (head >> 16) as u8;
    let b_src = (head >> 24) as u8;
    let sign_bits = if head & 0x80 != 0 { 0x8000_0000u32 } else { 0 };
    if dst + 3 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(3);
    let Ok(out) = <&mut [Lane16; 3]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(a_src, head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(b_src, head, tail, dst, 3, inputs, uniforms, consts) else {
        return false;
    };
    let sign = Lane4::splat_f32(f32::from_bits(sign_bits));
    for q in (0..4).step_by(2) {
        norm3_bin_pair(&a, &b, out, sign, q);
    }
    true
}

/// Computes a 3-component dot product then clamps it with the scalar operand.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_dot3_max(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + 1 > MAX_TEMPS {
        return false;
    }
    let (head, rest) = regs.split_at_mut(dst);
    let (out_slice, tail) = rest.split_at_mut(1);
    let Ok(out) = <&mut [Lane16; 1]>::try_from(out_slice) else {
        return false;
    };
    let Some(a) = resolve_run3(op.a(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(b) = resolve_run3(op.b(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    let Some(cap) = resolve_run1(op.c(), head, tail, dst, 1, inputs, uniforms, consts) else {
        return false;
    };
    for q in 0..4 {
        let av = a.quad(q);
        let bv = b.quad(q);
        let dot = av[0].mul(bv[0]).add(av[1].mul(bv[1])).add(av[2].mul(bv[2]));
        out[0].0[q] = dot.max(cap.quad(q));
    }
    true
}

/// Evaluates the cold scalar and vector tape ops from a runtime-length temporary file, so
/// all four `eval_tape_ops` monomorphizations share one copy of these arms.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_cold_op(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let kind = op.kind() & 0x1f;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    match kind {
        K_MOV => {
            let v = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            regs[dst] = Lane16(v);
        }
        K_NEG => {
            let v = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let not = op.kind() & 0x80 != 0;
            let mut out = [Lane4::zero(); 4];
            for q in 0..4 {
                out[q] = if not { v[q].not() } else { v[q].neg() };
            }
            regs[dst] = Lane16(out);
        }
        K_CMP => {
            let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
            let mut out = [Lane4::zero(); 4];
            match op.c() {
                CMP_LT => {
                    for q in 0..4 {
                        out[q] = a[q].lt(b[q]);
                    }
                }
                CMP_LE => {
                    for q in 0..4 {
                        out[q] = a[q].le(b[q]);
                    }
                }
                CMP_GT => {
                    for q in 0..4 {
                        out[q] = a[q].gt(b[q]);
                    }
                }
                CMP_GE => {
                    for q in 0..4 {
                        out[q] = a[q].ge(b[q]);
                    }
                }
                CMP_EQ => {
                    for q in 0..4 {
                        out[q] = a[q].eq(b[q]);
                    }
                }
                _ => {
                    for q in 0..4 {
                        out[q] = a[q].ne(b[q]);
                    }
                }
            }
            regs[dst] = Lane16(out);
        }
        K_AND => {
            let a = quads_of(lane_src(op.a(), 0, regs, mask, inputs, uniforms, consts));
            let b = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
            let mut out = [Lane4::zero(); 4];
            for q in 0..4 {
                out[q] = a[q].and(b[q]);
            }
            regs[dst] = Lane16(out);
        }
        K_VFMADD => {
            for k in 0..width {
                let x = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
                let y = quads_of(lane_src(op.b(), k, regs, mask, inputs, uniforms, consts));
                let z = quads_of(lane_src(op.c(), k, regs, mask, inputs, uniforms, consts));
                let mut out = [Lane4::zero(); 4];
                for q in 0..4 {
                    out[q] = x[q].mul_add(y[q], z[q]);
                }
                regs[(dst + k) & mask] = Lane16(out);
            }
        }
        _ => return false,
    }
    true
}

/// Applies one fast-range `sin` pair with shared constants, matching `sin_fast_v128` exactly.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn sin_fast_pair(
    x0: Lane4,
    x1: Lane4,
    inv_pi: Lane4,
    zero: Lane4,
    pi1: Lane4,
    pi2: Lane4,
    pi3: Lane4,
    c1: Lane4,
    c3: Lane4,
    c5: Lane4,
    c7: Lane4,
) -> (Lane4, Lane4) {
    let k0 = x0.mul(inv_pi).round().add(zero);
    let k1 = x1.mul(inv_pi).round().add(zero);
    let r0 = x0.sub(k0.mul(pi1)).sub(k0.mul(pi2)).sub(k0.mul(pi3));
    let r1 = x1.sub(k1.mul(pi1)).sub(k1.mul(pi2)).sub(k1.mul(pi3));
    let s0 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k0.0), 31);
    let s1 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k1.0), 31);
    let r20 = r0.mul(r0);
    let r21 = r1.mul(r1);
    let r40 = r20.mul(r20);
    let r41 = r21.mul(r21);
    let p0 = r40.mul_add(c7.mul_add(r20, c5), c3.mul_add(r20, c1));
    let p1 = r41.mul_add(c7.mul_add(r21, c5), c3.mul_add(r21, c1));
    let y0 = r0.mul(p0);
    let y1 = r1.mul(p1);
    (
        Lane4(core::arch::wasm32::v128_xor(y0.0, s0)),
        Lane4(core::arch::wasm32::v128_xor(y1.0, s1)),
    )
}

/// Writes `sin` for all 16 lanes; on wasm SIMD the in-range case shares one constant setup
/// across two-quad pairs, and the exact per-lane fallback stays outlined.
#[inline(always)]
fn sin_quads_into(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let lim = Lane4::splat_f32(65_536.0);
        let fast = x0
            .abs()
            .le(lim)
            .and(x1.abs().le(lim))
            .and(x2.abs().le(lim))
            .and(x3.abs().le(lim));
        if fast.mask_all() {
            let inv_pi = Lane4::splat_f32(core::f32::consts::FRAC_1_PI);
            let zero = Lane4::splat_f32(0.0);
            let pi1 = Lane4::splat_f32(3.140_625);
            let pi2 = Lane4::splat_f32(0.000_961_303_7);
            let pi3 = Lane4::splat_f32(6.349_878_8e-6);
            let c1 = Lane4::splat_f32(0.999_999_2);
            let c3 = Lane4::splat_f32(-0.166_656_76);
            let c5 = Lane4::splat_f32(0.008_313_191);
            let c7 = Lane4::splat_f32(-0.000_185_225_39);
            let (y0, y1) = sin_fast_pair(x0, x1, inv_pi, zero, pi1, pi2, pi3, c1, c3, c5, c7);
            out.0[0] = y0;
            out.0[1] = y1;
            let (y2, y3) = sin_fast_pair(x2, x3, inv_pi, zero, pi1, pi2, pi3, c1, c3, c5, c7);
            out.0[2] = y2;
            out.0[3] = y3;
            return;
        }
        sin_lane16_slow(x0, x1, x2, x3, out);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out.0[0] = x0.sin();
        out.0[1] = x1.sin();
        out.0[2] = x2.sin();
        out.0[3] = x3.sin();
    }
}

#[cfg(test)]
#[inline(always)]
fn sin_lane16(v: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    sin_quads_into(v.0[0], v.0[1], v.0[2], v.0[3], &mut out);
    out
}

/// Exact per-lane sine for angles outside the polynomial range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
fn sin_lane16_slow(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    out.0[0] = x0.sin();
    out.0[1] = x1.sin();
    out.0[2] = x2.sin();
    out.0[3] = x3.sin();
}

/// Applies one fast-range `cos` pair with shared constants, matching `cos_fast_v128` exactly.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn cos_fast_pair(
    x0: Lane4,
    x1: Lane4,
    inv_pi: Lane4,
    pi1: Lane4,
    pi2: Lane4,
    pi3: Lane4,
    c2: Lane4,
    c4: Lane4,
    c6: Lane4,
    c8: Lane4,
    one: Lane4,
) -> (Lane4, Lane4) {
    let k0 = x0.mul(inv_pi).round();
    let k1 = x1.mul(inv_pi).round();
    let r0 = x0.sub(k0.mul(pi1)).sub(k0.mul(pi2)).sub(k0.mul(pi3));
    let r1 = x1.sub(k1.mul(pi1)).sub(k1.mul(pi2)).sub(k1.mul(pi3));
    let s0 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k0.0), 31);
    let s1 = core::arch::wasm32::i32x4_shl(crate::math::trunc_i32_bounded_v128(k1.0), 31);
    let r20 = r0.mul(r0);
    let r21 = r1.mul(r1);
    let r40 = r20.mul(r20);
    let r41 = r21.mul(r21);
    let p010 = c2.mul_add(r20, one);
    let p011 = c2.mul_add(r21, one);
    let p230 = c6.mul_add(r20, c4);
    let p231 = c6.mul_add(r21, c4);
    let p0 = r40.mul_add(c8.mul_add(r40, p230), p010);
    let p1 = r41.mul_add(c8.mul_add(r41, p231), p011);
    (
        Lane4(core::arch::wasm32::v128_xor(p0.0, s0)),
        Lane4(core::arch::wasm32::v128_xor(p1.0, s1)),
    )
}

/// Writes `cos` for all 16 lanes; on wasm SIMD the in-range case shares one constant setup
/// across two-quad pairs, and the exact per-lane fallback stays outlined.
#[inline(always)]
fn cos_quads_into(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let lim = Lane4::splat_f32(65_536.0);
        let fast = x0
            .abs()
            .le(lim)
            .and(x1.abs().le(lim))
            .and(x2.abs().le(lim))
            .and(x3.abs().le(lim));
        if fast.mask_all() {
            let inv_pi = Lane4::splat_f32(core::f32::consts::FRAC_1_PI);
            let pi1 = Lane4::splat_f32(3.140_625);
            let pi2 = Lane4::splat_f32(0.000_961_303_7);
            let pi3 = Lane4::splat_f32(6.349_878_8e-6);
            let c2 = Lane4::splat_f32(-0.499_999_9);
            let c4 = Lane4::splat_f32(0.041_665_67);
            let c6 = Lane4::splat_f32(-0.001_386_861_1);
            let c8 = Lane4::splat_f32(0.000_023_476_086);
            let one = Lane4::splat_f32(1.0);
            let (y0, y1) = cos_fast_pair(x0, x1, inv_pi, pi1, pi2, pi3, c2, c4, c6, c8, one);
            out.0[0] = y0;
            out.0[1] = y1;
            let (y2, y3) = cos_fast_pair(x2, x3, inv_pi, pi1, pi2, pi3, c2, c4, c6, c8, one);
            out.0[2] = y2;
            out.0[3] = y3;
            return;
        }
        cos_lane16_slow(x0, x1, x2, x3, out);
        return;
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        out.0[0] = x0.cos();
        out.0[1] = x1.cos();
        out.0[2] = x2.cos();
        out.0[3] = x3.cos();
    }
}

#[cfg(test)]
#[inline(always)]
fn cos_lane16(v: Lane16) -> Lane16 {
    let mut out = Lane16::zero();
    cos_quads_into(v.0[0], v.0[1], v.0[2], v.0[3], &mut out);
    out
}

/// Exact per-lane cosine for angles outside the polynomial range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[cold]
#[inline(never)]
fn cos_lane16_slow(x0: Lane4, x1: Lane4, x2: Lane4, x3: Lane4, out: &mut Lane16) {
    out.0[0] = x0.cos();
    out.0[1] = x1.cos();
    out.0[2] = x2.cos();
    out.0[3] = x3.cos();
}

/// Resolves one quad source into four quads without a by-value `Lane16` return.
#[inline(always)]
fn lane_quads(
    src: u8,
    off: usize,
    regs: &TapeRegs,
    mask: usize,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> (Lane4, Lane4, Lane4, Lane4) {
    match lane_src(src, off, regs, mask, inputs, uniforms, consts) {
        LaneSrc::Lane(v) => (v.0[0], v.0[1], v.0[2], v.0[3]),
        LaneSrc::Splat(s) => (s, s, s, s),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sin(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (x0, x1, x2, x3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `sin(a * b)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sin_mul(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul(b0);
    let x1 = a1.mul(b1);
    let x2 = a2.mul(b2);
    let x3 = a3.mul(b3);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `sin(a * b + c)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_sin_madd(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let (c0, c1, c2, c3) = lane_quads(op.c(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul_add(b0, c0);
    let x1 = a1.mul_add(b1, c1);
    let x2 = a2.mul_add(b2, c2);
    let x3 = a3.mul_add(b3, c3);
    sin_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

/// Evaluates `cos(a * b)` for one scalar lane into `regs[dst]`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_cos_mul(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let (a0, a1, a2, a3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
    let (b0, b1, b2, b3) = lane_quads(op.b(), 0, regs, mask, inputs, uniforms, consts);
    let x0 = a0.mul(b0);
    let x1 = a1.mul(b1);
    let x2 = a2.mul(b2);
    let x3 = a3.mul(b3);
    cos_quads_into(x0, x1, x2, x3, &mut regs[dst]);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_cos_abs(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) {
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if op.c() == EXT_COS {
        let (x0, x1, x2, x3) = lane_quads(op.a(), 0, regs, mask, inputs, uniforms, consts);
        cos_quads_into(x0, x1, x2, x3, &mut regs[dst]);
    } else {
        let v = scalar_lane(op.a(), regs, mask, inputs, uniforms, consts);
        regs[dst] = v.abs();
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_deriv(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let Some(aux) = aux else { return false };
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    let v = scalar_lane(op.a(), regs, mask, inputs, uniforms, consts);
    let d = match op.c() {
        EXT_DFDX => v.dfdx(),
        EXT_DFDY => v.dfdy(),
        _ => v.fwidth(),
    };
    regs[dst] = if aux.deriv_scale == 1.0 {
        d
    } else {
        d.mul(Lane16::splat_f32(aux.deriv_scale))
    };
    true
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vbin_s(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let s = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let code = op.c();
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = match code {
                EXT_VADDS => a[q].add(s[q]),
                EXT_VSUBS => a[q].sub(s[q]),
                _ => s[q].sub(a[q]),
            };
        }
    }
    true
}

/// One quad of a scalar unary extension op.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_scalar_unary_quad(
    regs: &mut TapeRegs,
    dst: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let v = lane_at_q_slice(op.a(), 0, q, regs, mask, inputs, uniforms, consts);
    regs[dst].0[q] = match op.c() {
        EXT_FLOOR => v.floor(),
        EXT_FRACT => v.fract(),
        EXT_EXP => v.exp(),
        EXT_EXP2 => v.exp2(),
        EXT_LOG => v.log(),
        EXT_LOG2 => v.log2(),
        _ => return false,
    };
    true
}

/// Evaluates the scalar unary extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_scalar_unary(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if width != 1 || dst + width > MAX_TEMPS {
        return false;
    }
    for q in 0..4 {
        if !tape_scalar_unary_quad(regs, dst, q, op, inputs, uniforms, consts) {
            return false;
        }
    }
    true
}

#[inline(always)]
fn vec_un_extra_lane(code: u8, v: Lane4) -> Option<Lane4> {
    Some(match code {
        EXT_VNEG => v.neg(),
        EXT_VABS => v.abs(),
        EXT_VSQRT => v.sqrt(),
        EXT_VFLOOR => v.floor(),
        EXT_VFRACT => v.fract(),
        EXT_VEXP => v.exp(),
        EXT_VEXP2 => v.exp2(),
        EXT_VSIN => v.sin(),
        EXT_VCOS => v.cos(),
        _ => return None,
    })
}

/// One quad of a vector unary extension op.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_unary_quad(
    regs: &mut TapeRegs,
    dst: usize,
    off: usize,
    q: usize,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let mask = MAX_TEMPS - 1;
    let v = lane_at_q_slice(op.a(), off, q, regs, mask, inputs, uniforms, consts);
    let Some(out) = vec_un_extra_lane(op.c(), v) else {
        return false;
    };
    regs[dst].0[q] = out;
    true
}

/// Evaluates the vector unary extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_unary(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    for k in 0..width {
        let d = (dst + k) & mask;
        for q in 0..4 {
            if !tape_vec_unary_quad(regs, d, k, q, op, inputs, uniforms, consts) {
                return false;
            }
        }
    }
    true
}

/// Evaluates the scalar-broadcast extension ops added past `EXT_MUL_COS`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_vec_bin_s_extra(
    regs: &mut TapeRegs,
    op: &MicroOp,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
) -> bool {
    let width = usize::from((op.kind() >> 5) & 3) + 1;
    let mask = MAX_TEMPS - 1;
    let dst = op.dst() as usize & mask;
    if dst + width > MAX_TEMPS {
        return false;
    }
    let code = op.c();
    let s = quads_of(lane_src(op.b(), 0, regs, mask, inputs, uniforms, consts));
    let one = Lane4::splat_f32(1.0);
    for k in 0..width {
        let a = quads_of(lane_src(op.a(), k, regs, mask, inputs, uniforms, consts));
        let out = &mut regs[(dst + k) & mask];
        for q in 0..4 {
            out.0[q] = match code {
                EXT_VMAXS => a[q].max(s[q]),
                EXT_VMINS => a[q].min(s[q]),
                EXT_VDIVS => a[q].div(s[q]),
                EXT_VSTEPS => s[q].ge(a[q]).and(one),
                EXT_VSTEPR => a[q].ge(s[q]).and(one),
                EXT_VDIVR => s[q].div(a[q]),
                _ => return false,
            };
        }
    }
    true
}

/// Evaluates a tape over all 16 lanes at once, loading each operand only in the arm that
/// reads it so at most two Lane16 values stay live on x86-64.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_tape_ops<const N: usize, const FUSED: bool>(
    tape: &MicroTape,
    ops: &[MicroOp],
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
    mut discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    let consts = &tape.consts;
    // Every temporary lane is written before it is read, so the shared file needs no zeroing.
    let mut run_ctx = RunCtx {
        deltas: UvDeltas::none(),
        inputs,
        consts,
        active,
        fast_unit: None,
    };
    if FUSED && tape.uv_delta_count != 0 {
        run_ctx.deltas.resolve_into(tape, uniforms);
    }
    let mut uv_i = 0usize;
    let mut op_pos = 0usize;
    let mut skip_ops = 0u32;
    for op in ops {
        if FUSED && skip_ops > 0 {
            skip_ops -= 1;
            op_pos += 1;
            continue;
        }
        let cur_pos = op_pos;
        if FUSED {
            op_pos += 1;
        }
        let kind = op.kind() & 0x1f;
        if FUSED && kind.wrapping_sub(K_SAMPLE2D_MULS) < 2 {
            // A fused sample op resolves its unit once per run of taps that share it, so a
            // 9-tap blur reuses one level, filter and wrap resolution instead of per tap.
            let sampler = fused_sampler(op);
            if run_ctx.fast_unit.as_ref().map(|(cached, _)| *cached) != Some(sampler) {
                run_ctx.fast_unit = Some((sampler, samplers.fast_2d_unit(sampler)));
            }
            let unit = run_ctx
                .fast_unit
                .as_ref()
                .and_then(|(_, unit)| unit.as_ref());
            if kind == K_SAMPLE2D_MADD {
                if op.kind() & 0x80 != 0 {
                    let regs = &mut *tape_regs;
                    let run_ok = unit.is_some()
                        && run_ctx.deltas.all_scalar
                        && op.a() >> 6 == SRC_INPUT
                        && op.b() >> 6 == SRC_INPUT
                        && op.c() >= (SRC_CONST << 6);
                    let used = if run_ok {
                        tape_sample2d_madd_uv_run(
                            regs,
                            ops.get(cur_pos..).unwrap_or(&[]),
                            tape.uv_ops.get(uv_i..).unwrap_or(&[]),
                            &run_ctx,
                        )
                    } else {
                        0
                    };
                    if used != 0 {
                        uv_i += used;
                        skip_ops = used as u32 - 1;
                        continue;
                    }
                    let packed = tape.uv_ops.get(uv_i).copied().unwrap_or(0);
                    uv_i += 1;
                    tape_sample2d_madd_uv(
                        regs,
                        op,
                        packed,
                        inputs,
                        uniforms,
                        samplers,
                        active,
                        tape,
                        &run_ctx.deltas,
                        unit,
                    );
                } else {
                    let regs = &mut *tape_regs;
                    tape_sample2d_madd(regs, op, inputs, uniforms, consts, samplers, active, unit);
                }
            } else if op.kind() & 0x80 != 0 {
                let regs = &mut *tape_regs;
                let packed = tape.uv_ops.get(uv_i).copied().unwrap_or(0);
                uv_i += 1;
                tape_sample2d_muls_uv(
                    regs,
                    op,
                    packed,
                    inputs,
                    uniforms,
                    samplers,
                    active,
                    tape,
                    &run_ctx.deltas,
                    unit,
                );
            } else {
                let regs = &mut *tape_regs;
                tape_sample2d_muls(regs, op, inputs, uniforms, consts, samplers, active, unit);
            }
            continue;
        }
        let regs = &mut *tape_regs;
        match kind {
            K_SAMPLE2D => {
                tape_sample2d(regs, op, inputs, uniforms, consts, samplers, active);
            }
            K_DISCARD_IF => {
                if let Some(m) = discard_mask.as_deref_mut() {
                    tape_discard_if(&*regs, op, inputs, uniforms, consts, active, m);
                }
            }
            K_DISCARD_CMP => {
                if let Some(m) = discard_mask.as_deref_mut() {
                    tape_discard_cmp(&*regs, op, inputs, uniforms, consts, active, m);
                }
            }
            K_LOAD => {
                if !tape_load(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VMULS => {
                if op.kind() & 0x80 != 0 {
                    if !tape_vmul_chain(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vmuls(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VADD | K_VSUB | K_VMUL => {
                if op.kind() & 0x80 != 0 {
                    if !tape_vmul_chain(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vbin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_SUB | K_ADD | K_MUL | K_DIV | K_MAX | K_MIN => {
                if op.kind() & 0x80 != 0 {
                    let ok = if op.kind() & 0x1f == K_MIN {
                        tape_vec_clamp_s(regs, op, inputs, uniforms, consts)
                    } else {
                        tape_smoothstep(regs, op, inputs, uniforms, consts)
                    };
                    if !ok {
                        return false;
                    }
                } else if op.kind() & 0x60 == 0 {
                    if !tape_scalar_bin(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_vbin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_CLAMP => {
                if op.kind() & 0x80 != 0 {
                    if !tape_sub_div_clamp(regs, op, inputs, uniforms, consts) {
                        return false;
                    }
                } else if !tape_clamp(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_VFMADDS => {
                if !tape_vfmadds(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_MULADD => {
                if op.kind() & 0x80 != 0 {
                    tape_sin_madd(regs, op, inputs, uniforms, consts);
                } else if !tape_vfmadds(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_SELECT => tape_select(regs, op, inputs, uniforms, consts),
            K_POW => {
                if op.kind() & 0x80 != 0 {
                    tape_vec_mix_s(regs, op, inputs, uniforms, consts);
                } else {
                    tape_pow(regs, op, inputs, uniforms, consts);
                }
            }
            K_SQRT | K_RSQRT => tape_sqrt(regs, op, inputs, uniforms, consts),
            K_DOT3 => {
                if !tape_dot3(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_DOT3_MAX => {
                if op.kind() & 0x80 != 0 {
                    match op.c() {
                        EXT_FRAG_X | EXT_FRAG_Y => {
                            let Some(aux) = aux else { return false };
                            let dst = op.dst() as usize & (N - 1);
                            let src = if op.c() == EXT_FRAG_X {
                                aux.frag_x
                            } else {
                                aux.frag_y
                            };
                            // Reverse order keeps four v128 loads/stores; forward copies
                            // lower to eight 64-bit moves in LLVM's 64-byte memcpy.
                            for q in (0..4).rev() {
                                regs[dst].0[q] = src[q];
                            }
                        }
                        EXT_DFDX | EXT_DFDY | EXT_FWIDTH => {
                            if !tape_deriv(regs, op, inputs, uniforms, consts, aux) {
                                return false;
                            }
                        }
                        EXT_SIN => tape_sin(regs, op, inputs, uniforms, consts),
                        EXT_COS | EXT_ABS => tape_cos_abs(regs, op, inputs, uniforms, consts),
                        EXT_MUL_SIN => tape_sin_mul(regs, op, inputs, uniforms, consts),
                        EXT_MUL_COS => tape_cos_mul(regs, op, inputs, uniforms, consts),
                        EXT_VADDS | EXT_VSUBS | EXT_VSUBR => {
                            if !tape_vbin_s(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_FLOOR..=EXT_LOG2).contains(&code) => {
                            if !tape_scalar_unary(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_VNEG..=EXT_VCOS).contains(&code) => {
                            if !tape_vec_unary(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        code if (EXT_VMAXS..=EXT_VDIVR).contains(&code) => {
                            if !tape_vec_bin_s_extra(regs, op, inputs, uniforms, consts) {
                                return false;
                            }
                        }
                        _ => return false,
                    }
                } else if !tape_dot3_max(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_NORM3 => {
                if !tape_norm3(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            K_NORM3_BIN => {
                if !tape_norm3_bin(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
            _ => {
                if !tape_cold_op(regs, op, inputs, uniforms, consts) {
                    return false;
                }
            }
        }
    }
    let Some(out) = outs.first_mut() else {
        return false;
    };
    tape_out(tape, tape_regs, inputs, uniforms, out);
    true
}

/// Copies one temporary tape output lane into `out`; inlined so the four output channels
/// avoid an outlined call per batch.
#[inline(always)]
fn tape_out_temp(regs: &TapeRegs, src: u8, out: &mut Lane16) {
    *out = regs[usize::from(src) & (MAX_TEMPS - 1)];
}

/// Resolves one scalar or varying tape output lane into `out`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_out_scalar(
    src: u8,
    inputs: &[Lane16],
    uniforms: &[f32],
    consts: &[f32; MAX_TAPE_CONSTS],
    out: &mut Lane16,
) {
    let slot = (src & 63) as usize;
    *out = match src >> 6 {
        SRC_INPUT => inputs
            .get(slot)
            .copied()
            .unwrap_or_else(|| Lane16::splat_f32(f32::from_bits(u32::from(src)))),
        SRC_UNIFORM => Lane16::splat_f32(
            uniforms
                .get(slot)
                .copied()
                .unwrap_or_else(|| f32::from_bits(u32::from(src))),
        ),
        _ => Lane16::splat_f32(consts[usize::from(src) & (MAX_TAPE_CONSTS - 1)]),
    };
}

/// Resolves the four tape output lanes into `out`; shared by every `eval_tape_ops` copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn tape_out(
    tape: &MicroTape,
    regs: &TapeRegs,
    inputs: &[Lane16],
    uniforms: &[f32],
    out: &mut [Lane16; 4],
) {
    let consts = &tape.consts;
    let out_src = u32::from_le_bytes(tape.out);
    for (ch, slot) in out.iter_mut().enumerate() {
        let src = (out_src >> (ch * 8)) as u8;
        if src < 64 {
            tape_out_temp(regs, src, slot);
        } else {
            tape_out_scalar(src, inputs, uniforms, consts, slot);
        }
    }
}

/// Evaluates a tape with a by-value active mask, keeping callers off an address-taken copy.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn eval_tape_owned(
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    eval_tape(
        tape,
        inputs,
        uniforms,
        samplers,
        &active,
        outs,
        discard_mask,
        tape_regs,
        aux,
    )
}

/// Evaluates a tape for one 16-lane batch into `outs[0]`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn eval_tape(
    tape: &MicroTape,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: &Lane16,
    outs: &mut [[Lane16; 4]],
    mut discard_mask: Option<&mut u16>,
    tape_regs: &mut [Lane16; 32],
    aux: Option<&TapeAux<'_>>,
) -> bool {
    if usize::from(tape.inputs) > inputs.len() || usize::from(tape.uniforms) > uniforms.len() {
        return false;
    }
    let ops = tape.ops.get(..tape.len as usize).unwrap_or(&tape.ops);
    let need = usize::from(tape.num_temps) + if tape.needs_scratch() { 4 } else { 0 };
    if need <= 16 {
        let mask = discard_mask.as_deref_mut();
        if tape.has_fused() {
            eval_tape_ops::<16, true>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<16, false>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        }
    } else {
        let mask = discard_mask.as_deref_mut();
        if tape.has_fused() {
            eval_tape_ops::<32, true>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        } else {
            eval_tape_ops::<32, false>(
                tape, ops, inputs, uniforms, samplers, active, outs, mask, tape_regs, aux,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Lane4;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler, ShaderStage, TextureSampler};
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};

    fn program(vs: &str, fs: &str) -> CompiledProgram {
        compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    #[test]
    fn varying_color_is_recognized_from_reflection() {
        let prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
        );
        assert_eq!(
            recognize(&prog, true),
            Some(NativeFragKernel::VaryingColor {
                slot: 0,
                has_alpha: true,
                alpha_const: 1.0
            })
        );
    }

    #[test]
    fn masked_color_is_depth_only() {
        let prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
        );
        assert_eq!(recognize(&prog, false), Some(NativeFragKernel::DepthOnly));
    }

    #[test]
    fn discard_and_frag_depth_are_not_native() {
        let discard = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\nvoid main() { if (v_color.a < 0.5) discard; gl_FragColor = v_color; }",
        );
        assert_eq!(recognize(&discard, false), None);
        let depth = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; gl_FragDepth = 0.5; }",
        );
        assert_eq!(recognize(&depth, true), None);
    }

    #[test]
    fn textured_modulated_is_recognized_from_the_wide_stream() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
        let prog = program(VS, FS);
        assert_eq!(
            prog.fs.reflection.trivial, None,
            "modulated shader is not trivial"
        );
        assert_eq!(
            recognize(&prog, true),
            Some(NativeFragKernel::TexturedModulated {
                uv_slot: 0,
                sampler: 0,
                color: ColorMod::Uniform { offset: 0 },
            })
        );
    }

    const VS_VEC3: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_color;
varying vec3 v_rgb;
void main() { v_rgb = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    #[test]
    fn vec3_varying_color_gets_a_constant_alpha() {
        let prog = program(
            VS_VEC3,
            "precision highp float;\nvarying vec3 v_rgb;\nvoid main() { gl_FragColor = vec4(v_rgb, 1.0); }",
        );
        assert_eq!(prog.fs.reflection.trivial, None);
        assert_eq!(
            recognize(&prog, true),
            Some(NativeFragKernel::VaryingColor {
                slot: 0,
                has_alpha: false,
                alpha_const: 1.0
            })
        );
    }

    #[test]
    fn vec3_varying_color_evaluates_from_three_slots() {
        let prog = program(
            VS_VEC3,
            "precision highp float;\nvarying vec3 v_rgb;\nvoid main() { gl_FragColor = vec4(v_rgb, 1.0); }",
        );
        assert_eq!(
            prog.total_varying_slots, 3,
            "a vec3 varying allocates three scalar slots"
        );
        let kernel = recognize(&prog, true).expect("kernel");
        // Exactly the slots `Batch::fs_in` holds, so a fourth read would fall back to the VM.
        let inputs = [
            Lane16::splat_f32(0.25),
            Lane16::splat_f32(0.5),
            Lane16::splat_f32(0.75),
        ];
        let mut outs = [[Lane16::zero(); 4]; 1];
        let ran = kernel.eval_color(
            &inputs,
            &[],
            &NullSampler,
            Lane16::all_ones(),
            &mut outs,
            &mut [Lane16::zero(); 32],
        );
        assert!(
            ran,
            "a three-slot vec3 kernel must run instead of falling back to the VM"
        );
        assert_eq!(outs[0][0].to_array()[0], 0.25);
        assert_eq!(outs[0][1].to_array()[0], 0.5);
        assert_eq!(outs[0][2].to_array()[0], 0.75);
        assert_eq!(outs[0][3].to_array()[0], 1.0);
    }

    #[test]
    fn vec4_varying_color_evaluates_from_four_slots() {
        let prog = program(
            VS_VARY,
            "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
        );
        let kernel = recognize(&prog, true).expect("kernel");
        let inputs = [
            Lane16::splat_f32(0.1),
            Lane16::splat_f32(0.2),
            Lane16::splat_f32(0.3),
            Lane16::splat_f32(0.4),
        ];
        let mut outs = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color(
            &inputs,
            &[],
            &NullSampler,
            Lane16::all_ones(),
            &mut outs,
            &mut [Lane16::zero(); 32],
        ));
        assert_eq!(
            outs[0][3].to_array()[0],
            0.4,
            "the alpha form reads the fourth slot"
        );
    }

    #[test]
    fn plain_sample_without_reflection_falls_back_to_the_stream() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;
        let mut prog = program(VS, FS);
        prog.fs.reflection.trivial = None;
        assert_eq!(
            recognize(&prog, true),
            Some(NativeFragKernel::TexturedModulated {
                uv_slot: 0,
                sampler: 0,
                color: ColorMod::None,
            })
        );
    }

    const VS_LIT: &str = r#"
precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vNormal = uNormalMat * aNormal;
  vWorld = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}
"#;

    const FS_LIT: &str = r#"
precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
uniform float uShininess;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), uShininess);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) + vec3(1.0, 0.98, 0.92) * spec;
  gl_FragColor = vec4(col, 1.0);
}
"#;

    /// Deterministic 2D sampler, so a differential run never depends on texture storage.
    struct GradientSampler;

    impl TextureSampler for GradientSampler {
        fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            let (us, vs) = (u.to_f32s(), v.to_f32s());
            let mut px = [[0.0f32; 4]; 4];
            for (l, row) in px.iter_mut().enumerate() {
                let (a, b) = (us[l], vs[l]);
                let f = |x: f32| x - x.floor();
                *row = [
                    f(a * 7.0 + 0.13),
                    f(b * 5.0 + 0.27),
                    f(a * b * 3.0 + 0.41),
                    f(a + b + 0.5),
                ];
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
            (8.0, 8.0)
        }
    }

    const AQ_VS: &str = r#"
uniform mat4 viewProjection;
uniform vec3 lightWorldPos;
uniform mat4 world;
uniform mat4 viewInverse;
uniform mat4 worldInverseTranspose;
attribute vec4 position;
attribute vec3 normal;
attribute vec2 texCoord;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
void main() {
  v_texCoord = texCoord;
  v_position = (viewProjection * world * position);
  v_normal = (worldInverseTranspose * vec4(normal, 0)).xyz;
  v_surfaceToLight = lightWorldPos - (world * position).xyz;
  v_surfaceToView = (viewInverse[3] - (world * position)).xyz;
  gl_Position = v_position;
}
"#;

    const AQ_FS_NOFOG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
  precision highp float;
#else
  precision mediump float;
#endif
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
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  gl_FragColor = outColor;
}
"#;

    const AQ_FS_FOG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
  precision highp float;
#else
  precision mediump float;
#endif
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
uniform float fogPower;
uniform float fogMult;
uniform float fogOffset;
uniform vec4 fogColor;
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  outColor = mix(outColor, vec4(fogColor.rgb, diffuseColor.a),
   clamp(pow((v_position.z / v_position.w), fogPower) * fogMult - fogOffset,0.0,1.0));
  gl_FragColor = outColor;
}
"#;

    const THREE_VS: &str = r#"
precision highp float;
attribute vec3 position;
attribute vec3 normal;
attribute vec2 uv;
uniform mat4 modelViewMatrix;
uniform mat4 projectionMatrix;
uniform mat3 normalMatrix;
varying vec3 vNormal;
varying vec3 vViewPosition;
varying vec2 vUv;
void main() {
  vUv = uv;
  vNormal = normalize(normalMatrix * normal);
  vec4 mvPosition = modelViewMatrix * vec4(position, 1.0);
  vViewPosition = -mvPosition.xyz;
  gl_Position = projectionMatrix * mvPosition;
}
"#;

    const THREE_FS: &str = r#"
precision highp float;
uniform vec3 diffuse;
uniform vec3 specular;
uniform float shininess;
uniform vec3 ambientLightColor;
uniform vec3 directionalLightColor;
uniform vec3 directionalLightDirection;
uniform sampler2D map;
varying vec3 vNormal;
varying vec3 vViewPosition;
varying vec2 vUv;
void main() {
  vec4 mapColor = texture2D(map, vUv);
  vec3 normal = normalize(vNormal);
  vec3 lightDir = normalize(-directionalLightDirection);
  float ndotl = max(dot(normal, lightDir), 0.0);
  vec3 halfDir = normalize(lightDir + normalize(vViewPosition));
  float spec = pow(max(dot(normal, halfDir), 0.0), shininess);
  vec3 outgoing = ambientLightColor * diffuse * mapColor.rgb
    + directionalLightColor * diffuse * mapColor.rgb * ndotl
    + directionalLightColor * specular * spec;
  gl_FragColor = vec4(outgoing, mapColor.a);
}
"#;

    const THREE_FS_LAMBERT: &str = r#"
precision highp float;
uniform vec3 diffuse;
uniform vec3 ambientLightColor;
uniform vec3 directionalLightColor;
uniform vec3 directionalLightDirection;
uniform sampler2D map;
varying vec3 vNormal;
varying vec2 vUv;
void main() {
  vec4 mapColor = texture2D(map, vUv);
  vec3 normal = normalize(vNormal);
  vec3 lightDir = normalize(-directionalLightDirection);
  float ndotl = max(dot(normal, lightDir), 0.0);
  vec3 outgoing = ambientLightColor * diffuse * mapColor.rgb
    + directionalLightColor * diffuse * mapColor.rgb * ndotl;
  gl_FragColor = vec4(outgoing, mapColor.a);
}
"#;

    /// xorshift32, so every differential run uses the same inputs.
    struct Rng(u32);

    impl Rng {
        fn f32(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 >> 8) as f32 / 16_777_216.0 * 4.0 - 2.0
        }
    }

    fn builtins() -> FragmentBuiltins {
        let z = Lane16::zero();
        FragmentBuiltins {
            frag_coord_x: z,
            frag_coord_y: z,
            frag_coord_z: z,
            frag_coord_w: z,
            front_facing: z,
            point_coord_x: z,
            point_coord_y: z,
        }
    }

    /// Fills every fragment uniform with a plausible value; `shininess`/`fogPower` stay positive.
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
                per as usize
            } else {
                d.array_stride as usize
            };
            for e in 0..elems {
                for k in 0..per {
                    let v = match d.name.as_str() {
                        "uShininess" | "shininess" => 8.0 + rng.f32().abs(),
                        "specularFactor" | "fogMult" => rng.f32().abs(),
                        "fogPower" => 1.0 + rng.f32().abs(),
                        "fogOffset" => rng.f32() * 0.25,
                        "gaussianWeights" => rng.f32().abs() + 0.01,
                        _ => rng.f32() * 0.5 + 0.5,
                    };
                    if let Some(slot) = u.get_mut(off as usize + e * stride + k as usize) {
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
                    *lane = if (i + l) % 4 == 0 { 0.0 } else { rng.f32() };
                }
                Lane16::from_array(lanes)
            })
            .collect()
    }

    /// Bit pattern of every lane, so a differential assertion can demand exact equality.
    fn bits(v: Lane16) -> [u32; 16] {
        v.to_array().map(f32::to_bits)
    }

    /// A 256x256 POT RGBA8 texture with a non-repeating pattern, so REPEAT and CLAMP differ.
    fn blur_texture() -> crate::texture::Texture {
        use crate::texture::{TexDataType, TexFormat, Texture, TextureTarget, UnpackParams};
        let mut bytes = Vec::with_capacity(256 * 256 * 4);
        for y in 0..256u32 {
            for x in 0..256u32 {
                bytes.extend_from_slice(&[
                    (x * 7 + y * 13) as u8,
                    (x * 29 + y * 3) as u8,
                    (x ^ (y * 5)) as u8,
                    255,
                ]);
            }
        }
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            256,
            256,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&bytes),
            UnpackParams::default(),
        )
        .expect("upload");
        tex
    }

    /// The same bound units with the resolved-unit fast path turned off, so a tape test can
    /// compare direct accumulation against the scratch-array path bit for bit. Also counts
    /// resolutions, which proves a tap run resolves its unit once instead of once per tap.
    struct Probe<'a> {
        inner: &'a crate::texture::BoundSamplers<'a>,
        resolves: core::cell::Cell<u32>,
        disable: bool,
    }

    impl<'a> Probe<'a> {
        fn new(inner: &'a crate::texture::BoundSamplers<'a>, disable: bool) -> Self {
            Self {
                inner,
                resolves: core::cell::Cell::new(0),
                disable,
            }
        }
    }

    impl TextureSampler for Probe<'_> {
        fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
            self.resolves.set(self.resolves.get() + 1);
            if self.disable {
                None
            } else {
                self.inner.fast_2d_unit(sampler)
            }
        }

        fn sample_2d_16(
            &self,
            sampler: u8,
            u: &Lane16,
            v: &Lane16,
            active: &Lane16,
            out: &mut [Lane16; 4],
        ) {
            self.inner.sample_2d_16(sampler, u, v, active, out);
        }

        fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
            self.inner.sample_2d(sampler, u, v)
        }

        fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.inner.sample_2d_lod(sampler, u, v, lod)
        }

        fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
            self.inner.sample_cube(sampler, x, y, z)
        }

        fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.inner.texel_fetch_2d(sampler, x, y, lod)
        }

        fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
            self.inner.texture_size_2d(sampler, lod)
        }
    }

    /// Nine-tap blur tapes accumulate through the resolved unit for `REPEAT` and
    /// `CLAMP_TO_EDGE`, and stay bit-identical to the scratch-array path.
    #[test]
    fn blur9_taps_use_the_resolved_unit_and_match_the_scratch_path() {
        use crate::texture::{resolve_fast_2d, BoundSamplers, SamplerState, WrapMode};
        const FS: &str = r#"
precision mediump float;
uniform sampler2D uTex;
uniform vec2 uTexel;
varying vec2 v_uv;
void main() {
  vec4 s = texture2D(uTex, v_uv) * 0.2;
  s += texture2D(uTex, v_uv + vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, v_uv - vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, v_uv + vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv - vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv + uTexel) * 0.1;
  s += texture2D(uTex, v_uv - uTexel) * 0.1;
  s += texture2D(uTex, v_uv + vec2(uTexel.x, -uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv + vec2(-uTexel.x, uTexel.y)) * 0.1;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = recognize(&prog, true).expect("blur9 is a native kernel");
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!("blur9 is a micro tape")
        };
        let ops = &tape.ops[..tape.len as usize];
        let taps = ops
            .iter()
            .filter(|op| matches!(op.kind() & 0x1f, K_SAMPLE2D_MULS | K_SAMPLE2D_MADD))
            .count();
        assert_eq!(taps, 9, "blur9 fuses every tap");
        let packed = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
        assert_eq!(packed, 8, "eight offset taps ride the packed-UV path");
        assert_eq!(taps - packed, 1, "the base tap has no offset to pack");

        let tex = blur_texture();
        let mut rng = Rng(0x51ed_270b);
        let mut vm = ShaderVm::new();
        for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
            let state = SamplerState {
                wrap_s: wrap,
                wrap_t: wrap,
                ..SamplerState::default()
            };
            assert!(
                resolve_fast_2d(&tex, &state).is_some(),
                "{wrap:?} must resolve to a fast POT unit"
            );
            let mut bound = BoundSamplers::new();
            assert!(bound.bind(0, &tex, state));
            let fast = Probe::new(&bound, false);
            let plain = Probe::new(&bound, true);
            for _ in 0..24 {
                let uniforms = uniforms_for(&prog, &mut rng);
                let inputs = inputs_for(&prog, &mut rng);
                let active = Lane16::all_ones();
                let mut fast_out = [[Lane16::zero(); 4]; 1];
                let mut slow_out = [[Lane16::zero(); 4]; 1];
                let before = fast.resolves.get();
                assert!(kernel.eval_color(
                    &inputs,
                    &uniforms,
                    &fast,
                    active,
                    &mut fast_out,
                    &mut [Lane16::zero(); 32],
                ));
                assert_eq!(
                    fast.resolves.get() - before,
                    1,
                    "{wrap:?} resolves one unit per tap run, not one per tap"
                );
                let slow_before = plain.resolves.get();
                assert!(kernel.eval_color(
                    &inputs,
                    &uniforms,
                    &plain,
                    active,
                    &mut slow_out,
                    &mut [Lane16::zero(); 32],
                ));
                assert_eq!(
                    plain.resolves.get() - slow_before,
                    1,
                    "the control asks once per run and is told no"
                );
                for ch in 0..4 {
                    assert_eq!(
                        bits(fast_out[0][ch]),
                        bits(slow_out[0][ch]),
                        "{wrap:?} channel {ch} differs from the scratch path"
                    );
                }
                // The VM resolves each quad on its own, so it is the independent reference.
                vm.init_draw(&prog.fs, &uniforms, &bound);
                let mut vm_out = [[Lane16::zero(); 4]; 1];
                vm.exec_fragment(
                    &prog.fs,
                    &uniforms,
                    &bound,
                    &builtins(),
                    &inputs,
                    active,
                    &mut vm_out,
                );
                for ch in 0..3 {
                    assert_eq!(
                        bits(fast_out[0][ch]),
                        bits(vm_out[0][ch]),
                        "{wrap:?} channel {ch} differs from the VM"
                    );
                }
            }
        }
    }

    /// Runs the native kernel and the VM on one batch and compares every output bit.
    fn parity(vs: &str, fs: &str, rounds: u32) -> NativeFragKernel {
        let prog = program(vs, fs);
        parity_compiled(&prog, rounds)
    }

    fn parity_compiled(prog: &CompiledProgram, rounds: u32) -> NativeFragKernel {
        let kernel = parity_any_compiled(prog, rounds);
        assert!(
            matches!(kernel, NativeFragKernel::Micro(_)),
            "expected a micro tape"
        );
        kernel
    }

    /// Runs the native kernel and the VM on one batch and compares every output bit.
    fn parity_any_compiled(prog: &CompiledProgram, rounds: u32) -> NativeFragKernel {
        let kernel = recognize(prog, true).expect("recognized");
        check_kernel_parity(prog, &kernel, rounds);
        kernel
    }

    fn check_kernel_parity(prog: &CompiledProgram, kernel: &NativeFragKernel, rounds: u32) {
        let sampler = GradientSampler;
        let mut rng = Rng(0x9e37_79b9);
        let mut vm = ShaderVm::new();
        let zero_quads = [Lane4::zero(); 4];
        let aux = TapeAux {
            frag_x: &zero_quads,
            frag_y: &zero_quads,
            deriv_scale: 1.0,
        };
        for _ in 0..rounds {
            let uniforms = uniforms_for(prog, &mut rng);
            let inputs = inputs_for(prog, &mut rng);
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            let active = Lane16::all_ones();
            vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &builtins(),
                &inputs,
                active,
                &mut vm_out,
            );
            let mut native_out = [[Lane16::zero(); 4]; 1];
            assert!(kernel.eval_color_ctx(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut native_out,
                &mut [Lane16::zero(); 32],
                Some(&aux),
            ));
            for ch in 0..4 {
                assert_eq!(
                    bits(native_out[0][ch]),
                    bits(vm_out[0][ch]),
                    "channel {ch} differs from the VM"
                );
            }
        }
    }

    #[test]
    fn micro_tape_tracks_temp_bounds() {
        let lit = recognize(&program(VS_LIT, FS_LIT), true).expect("lit");
        let NativeFragKernel::Micro(lit) = lit else {
            unreachable!()
        };
        assert!(
            lit.num_temps <= 16,
            "lit_sphere_3d num_temps={}",
            lit.num_temps
        );
        let fog = recognize(&program(AQ_VS, AQ_FS_FOG), true).expect("fog");
        let NativeFragKernel::Micro(fog) = fog else {
            unreachable!()
        };
        assert!(
            fog.num_temps <= 16,
            "diffuse_fog num_temps={}",
            fog.num_temps
        );
    }

    #[test]
    fn micro_tape_stays_compact() {
        let size = core::mem::size_of::<NativeFragKernel>();
        println!("size_of::<NativeFragKernel>() = {size}");
        // 122 five-byte micro-ops plus the constant window, UV deltas and output operands.
        assert!(size <= 720, "kernel is {size} bytes");
    }

    #[test]
    fn lit_sphere_is_a_micro_tape_and_matches_the_vm() {
        let kernel = parity(VS_LIT, FS_LIT, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert!(!tape.has_fused(), "lit_sphere has no fused sample ops");
    }

    #[test]
    fn aquarium_diffuse_is_a_micro_tape_and_matches_the_vm() {
        parity(AQ_VS, AQ_FS_NOFOG, 64);
        parity(AQ_VS, AQ_FS_FOG, 64);
    }

    #[test]
    fn threejs_lambert_and_blinn_phong_are_micro_tapes() {
        parity(THREE_VS, THREE_FS_LAMBERT, 64);
        parity(THREE_VS, THREE_FS, 64);
    }

    #[test]
    fn sqrt_and_length_are_micro_tapes_and_match_the_vm() {
        const FS_LEN: &str = r#"
precision highp float;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vec3 n = normalize(vNormal);
  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);
  gl_FragColor = vec4(n * d, length(vWorld));
}
"#;
        parity(VS_LIT, FS_LEN, 64);
    }

    #[test]
    fn a_specialized_fog_stage_still_matches_the_vm() {
        // `specialize_uniforms` folds a known uniform branch into literals; the tape must
        // recognize and reproduce the folded stage as well as the raw one.
        let vs = crate::shader::glsl::compile_stage(AQ_VS, ShaderStage::Vertex, GlApi::WebGl1)
            .expect("vs compiles");
        let fs =
            crate::shader::glsl::compile_stage(AQ_FS_FOG, ShaderStage::Fragment, GlApi::WebGl1)
                .expect("fs compiles");
        let linked = crate::shader::link::link_raw(vs, fs, &[]).expect("links");
        let shininess = linked
            .uniforms
            .iter()
            .find(|u| u.name == "shininess")
            .and_then(|u| u.fs_offset)
            .expect("shininess offset");
        let specialized =
            crate::shader::opt::specialize_uniforms(&linked.fs, &[(u32::from(shininess), 24.0)])
                .expect("specializes");
        let prog = CompiledProgram {
            fs: specialized,
            vs: crate::shader::opt::optimize_and_verify(linked.vs).expect("vs optimizes"),
            attributes: linked.attributes,
            uniforms: linked.uniforms,
            varyings: linked.varyings,
            total_varying_slots: linked.total_varying_slots,
            vs_uniform_f32s: linked.vs_uniform_f32s,
            fs_uniform_f32s: linked.fs_uniform_f32s,
            flat_varying_mask: linked.flat_varying_mask,
        };
        let kernel = recognize(&prog, true).expect("specialized stage is recognized");
        assert!(matches!(kernel, NativeFragKernel::Micro(_)));
        let sampler = GradientSampler;
        let mut rng = Rng(0x5bd1_e995);
        let mut vm = ShaderVm::new();
        for _ in 0..32 {
            let uniforms = uniforms_for(&prog, &mut rng);
            let inputs = inputs_for(&prog, &mut rng);
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let active = Lane16::all_ones();
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &builtins(),
                &inputs,
                active,
                &mut vm_out,
            );
            let mut native_out = [[Lane16::zero(); 4]; 1];
            assert!(kernel.eval_color(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut native_out,
                &mut [Lane16::zero(); 32],
            ));
            for ch in 0..4 {
                assert_eq!(bits(native_out[0][ch]), bits(vm_out[0][ch]), "channel {ch}");
            }
        }
    }

    #[test]
    fn specialized_aquarium_diffuse_fog_is_a_micro_tape_and_matches_the_vm() {
        let vs = crate::shader::glsl::compile_stage(AQ_VS, ShaderStage::Vertex, GlApi::WebGl1)
            .expect("vs compiles");
        let fs =
            crate::shader::glsl::compile_stage(AQ_FS_FOG, ShaderStage::Fragment, GlApi::WebGl1)
                .expect("fs compiles");
        let linked = crate::shader::link::link_raw(vs, fs, &[]).expect("links");
        let slot = |name: &str| {
            linked
                .uniforms
                .iter()
                .find(|u| u.name == name)
                .and_then(|u| u.fs_offset)
                .expect(name)
        };
        let (shininess, fog_power) = (slot("shininess"), slot("fogPower"));
        let specialized = crate::shader::opt::specialize_uniforms(
            &linked.fs,
            &[(u32::from(shininess), 50.0), (u32::from(fog_power), 14.5)],
        )
        .expect("specializes");
        let prog = CompiledProgram {
            fs: specialized,
            vs: crate::shader::opt::optimize_and_verify(linked.vs).expect("vs optimizes"),
            attributes: linked.attributes,
            uniforms: linked.uniforms,
            varyings: linked.varyings,
            total_varying_slots: linked.total_varying_slots,
            vs_uniform_f32s: linked.vs_uniform_f32s,
            fs_uniform_f32s: linked.fs_uniform_f32s,
            flat_varying_mask: linked.flat_varying_mask,
        };
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert!(
            usize::from(tape.len) <= MAX_TAPE_OPS,
            "tape length fits the op cap"
        );
    }

    #[test]
    fn matcap_style_normal_mapped_tex2d_matches_the_vm() {
        const FS_MATCAP: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
varying vec3 vNormal;
void main() {
  vec3 vn = normalize(vNormal);
  vec2 uv = vec2(vn.x, -vn.y) * 0.49 + vec2(0.5);
  gl_FragColor = texture2D(u_matcap, uv);
}
"#;
        let prog = program(VS_LIT, FS_MATCAP);
        assert_eq!(
            recognize(&prog, true),
            Some(NativeFragKernel::NormalMappedTex2D {
                normal_slot: 0,
                uv_scale: [0.49, 0.49],
                uv_bias: [0.5, 0.5],
                neg: [false, true],
                fused: true,
                sampler: 0,
                color: ColorMod::None,
            })
        );
        parity_any_compiled(&prog, 64);

        const FS_PLAIN: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
varying vec3 vNormal;
void main() {
  vec2 uv = normalize(vNormal).xy * 0.5 + 0.5;
  gl_FragColor = texture2D(u_matcap, uv);
}
"#;
        let plain = program(VS_LIT, FS_PLAIN);
        assert_eq!(
            recognize(&plain, true),
            Some(NativeFragKernel::NormalMappedTex2D {
                normal_slot: 0,
                uv_scale: [0.5, 0.5],
                uv_bias: [0.5, 0.5],
                neg: [false, false],
                fused: false,
                sampler: 0,
                color: ColorMod::None,
            })
        );
        parity_any_compiled(&plain, 64);

        const FS_TINT: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
uniform vec4 u_tint;
varying vec3 vNormal;
void main() {
  vec2 uv = normalize(vNormal).xy * vec2(0.5, -0.5) + vec2(0.5, 0.5);
  gl_FragColor = texture2D(u_matcap, uv) * u_tint;
}
"#;
        let tint = program(VS_LIT, FS_TINT);
        assert_eq!(
            recognize(&tint, true),
            Some(NativeFragKernel::NormalMappedTex2D {
                normal_slot: 0,
                uv_scale: [0.5, -0.5],
                uv_bias: [0.5, 0.5],
                neg: [false, false],
                fused: true,
                sampler: 0,
                color: ColorMod::Uniform { offset: 0 },
            })
        );
        parity_any_compiled(&tint, 64);
    }

    #[test]
    fn textured_tape_with_a_pre_sample_temp_matches_the_vm() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
attribute vec2 a_uv;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  v_normal = a_normal;
  v_uv = a_uv;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  vec3 n = normalize(v_normal);
  vec4 t = texture2D(u_tex, v_uv);
  gl_FragColor = t + vec4(n, 1.0);
}
"#;
        parity(VS, FS, 64);
    }

    #[test]
    fn eval_color_discard_leaves_non_discard_kernels_unchanged() {
        let prog = program(VS_LIT, FS_LIT);
        let kernel = recognize(&prog, true).expect("recognized");
        assert!(!kernel.uses_discard());
        let sampler = GradientSampler;
        let mut rng = Rng(0x1234_5678);
        let uniforms = uniforms_for(&prog, &mut rng);
        let inputs = inputs_for(&prog, &mut rng);
        let active = Lane16::all_ones();
        let mut plain = [[Lane16::zero(); 4]; 1];
        let mut with_mask = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut plain,
            &mut [Lane16::zero(); 32],
        ));
        let mut discard_mask = 0xFFFF;
        assert!(kernel.eval_color_discard(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut with_mask,
            &mut discard_mask,
            &mut [Lane16::zero(); 32],
        ));
        assert_eq!(discard_mask, 0);
        for ch in 0..4 {
            assert_eq!(bits(plain[0][ch]), bits(with_mask[0][ch]));
        }
    }

    const VS_CLIP: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
attribute vec3 a_local;
varying vec3 v_normal;
varying vec3 v_local;
void main() {
  v_normal = a_normal;
  v_local = a_local;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

    const FS_CLIP_CAP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
uniform float u_clip;
uniform float u_cap;
void main() {
  if (u_cap < 0.5 && v_local.y > u_clip) discard;
  vec3 n = normalize(v_normal);
  float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
  gl_FragColor = vec4(n * diff, 1.0);
}
"#;

    const FS_CLIP_CMP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
uniform float u_clip;
void main() {
  if (v_local.y > u_clip) discard;
  vec3 n = normalize(v_normal);
  float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
  gl_FragColor = vec4(n * diff, 1.0);
}
"#;

    fn mask_from_bits(bits: u16) -> Lane16 {
        Lane16(core::array::from_fn(|q| {
            Lane4::from_bits(core::array::from_fn(|l| {
                if bits & (1 << (q * 4 + l)) != 0 {
                    u32::MAX
                } else {
                    0
                }
            }))
        }))
    }

    fn discard_parity(prog: &CompiledProgram, cap: Option<f32>, rounds: u32) {
        assert_eq!(
            recognize(prog, true),
            None,
            "default recognize must reject discard"
        );
        assert_eq!(
            recognize_opts(prog, false, true),
            None,
            "a masked-color discard shader must stay on the VM"
        );
        let kernel = recognize_opts(prog, true, true).expect("discard kernel recognized");
        assert!(
            matches!(kernel, NativeFragKernel::Micro(_)),
            "expected a micro tape"
        );
        assert!(kernel.uses_discard());
        let cap_offset = prog
            .uniforms
            .iter()
            .find(|u| u.name == "u_cap")
            .and_then(|u| u.fs_offset)
            .map(|o| o as usize);
        let sampler = GradientSampler;
        let mut rng = Rng(0x6a09_e667);
        let mut vm = ShaderVm::new();
        for round in 0..rounds {
            let mut uniforms = uniforms_for(prog, &mut rng);
            if let (Some(off), Some(value)) = (cap_offset, cap) {
                uniforms[off] = value;
            }
            let inputs = inputs_for(prog, &mut rng);
            let active = if round % 3 == 0 {
                mask_from_bits(0x3653)
            } else {
                Lane16::all_ones()
            };
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            let alive = vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &builtins(),
                &inputs,
                active,
                &mut vm_out,
            );
            let mut native_out = [[Lane16::zero(); 4]; 1];
            let mut discard_mask = 0u16;
            assert!(kernel.eval_color_discard(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut native_out,
                &mut discard_mask,
                &mut [Lane16::zero(); 32],
            ));
            let mut ignored = [[Lane16::zero(); 4]; 1];
            assert!(
                !kernel.eval_color(
                    &inputs,
                    &uniforms,
                    &sampler,
                    active,
                    &mut ignored,
                    &mut [Lane16::zero(); 32],
                ),
                "eval_color must not drop discards"
            );
            let active_bits = lane16_bits(active);
            let want_discard = active_bits & !lane16_bits(alive);
            assert_eq!(
                discard_mask, want_discard,
                "discard mask differs from the VM"
            );
            let native = [
                bits(native_out[0][0]),
                bits(native_out[0][1]),
                bits(native_out[0][2]),
                bits(native_out[0][3]),
            ];
            let expected = [
                bits(vm_out[0][0]),
                bits(vm_out[0][1]),
                bits(vm_out[0][2]),
                bits(vm_out[0][3]),
            ];
            for ch in 0..4 {
                for lane in 0..16 {
                    let survivor =
                        active_bits & (1 << lane) != 0 && discard_mask & (1 << lane) == 0;
                    if survivor {
                        assert_eq!(
                            native[ch][lane], expected[ch][lane],
                            "channel {ch} lane {lane} differs from the VM"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn clipping_style_discard_matches_the_vm() {
        let prog = program(VS_CLIP, FS_CLIP_CAP);
        discard_parity(&prog, Some(0.0), 64);
        discard_parity(&prog, Some(1.0), 16);
    }

    #[test]
    fn if_cmp_discard_matches_the_vm() {
        let prog = program(VS_CLIP, FS_CLIP_CMP);
        discard_parity(&prog, None, 64);
    }

    /// A batch's color must not depend on which other lanes in it are covered, because the
    /// rasterizer writes only the active lanes of each batch.
    #[test]
    fn micro_tape_color_is_independent_of_the_active_mask() {
        let prog = program(AQ_VS, AQ_FS_FOG);
        let kernel = recognize(&prog, true).expect("recognized");
        let sampler = GradientSampler;
        let mut rng = Rng(0x1234_5678);
        let uniforms = uniforms_for(&prog, &mut rng);
        let inputs = inputs_for(&prog, &mut rng);
        let partial = Lane16::from_array([
            -1.0, -1.0, 0.0, 0.0, -1.0, 0.0, -1.0, 0.0, 0.0, -1.0, -1.0, 0.0, -1.0, -1.0, 0.0, 0.0,
        ]);
        let mut whole = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color(
            &inputs,
            &uniforms,
            &sampler,
            Lane16::all_ones(),
            &mut whole,
            &mut [Lane16::zero(); 32],
        ));
        let mut part = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color(
            &inputs,
            &uniforms,
            &sampler,
            partial,
            &mut part,
            &mut [Lane16::zero(); 32],
        ));
        for ch in 0..4 {
            assert_eq!(bits(whole[0][ch]), bits(part[0][ch]), "channel {ch}");
        }
    }

    const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

    const VS_FULLSCREEN: &str = r#"
precision highp float;
attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;

    const FS_BLUR9: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uTexel;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2;
  s += texture2D(uTex, vUv + vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, vUv - vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, vUv + vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv - vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv + uTexel) * 0.1;
  s += texture2D(uTex, vUv - uTexel) * 0.1;
  s += texture2D(uTex, vUv + vec2(uTexel.x, -uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv + vec2(-uTexel.x, uTexel.y)) * 0.1;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;

    #[test]
    fn multi_tap_blur9_is_a_micro_tape_and_matches_the_vm() {
        let prog = program(VS_FULLSCREEN, FS_BLUR9);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert_eq!(
            tape.len, 9,
            "nine-tap blur absorbs all UV offsets into nine sample ops"
        );
        assert!(tape.num_temps <= 16);
        assert!(usize::from(tape.num_temps) <= MAX_TEMPS - 4);
        assert!(tape.needs_scratch(), "fused taps reserve the scratch lanes");
        assert!(tape.has_fused());
        let ops = &tape.ops[..tape.len as usize];
        let fused_muls = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS)
            .count();
        let fused_madd = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MADD)
            .count();
        assert_eq!(
            (fused_muls, fused_madd),
            (1, 8),
            "one mul tap and eight madd taps fuse"
        );
        let uv_path = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
        assert_eq!(
            uv_path, 8,
            "the eight shifted taps take the shifted-sample path"
        );
        assert_eq!(
            tape.uv_deltas[..2].iter().filter(|&&d| d != 0).count(),
            2,
            "the two texel offsets share one delta entry each"
        );
    }

    const BLUR_FS_WEBGL: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff1;
uniform vec2 uOff2;
uniform vec2 uOff3;
uniform vec2 uOff4;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2042;
  s += texture2D(uTex, vUv + uOff1) * 0.1802;
  s += texture2D(uTex, vUv - uOff1) * 0.1802;
  s += texture2D(uTex, vUv + uOff2) * 0.1238;
  s += texture2D(uTex, vUv - uOff2) * 0.1238;
  s += texture2D(uTex, vUv + uOff3) * 0.0663;
  s += texture2D(uTex, vUv - uOff3) * 0.0663;
  s += texture2D(uTex, vUv + uOff4) * 0.0276;
  s += texture2D(uTex, vUv - uOff4) * 0.0276;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;

    #[test]
    fn webgl_blur9_case_is_a_micro_tape_and_matches_the_vm() {
        let prog = program(VS_FULLSCREEN, BLUR_FS_WEBGL);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert_eq!(
            tape.len, 9,
            "all eight shifted taps fuse into the nine sample ops"
        );
        assert!(tape.needs_scratch());
        assert!(tape.has_fused());
        assert!(usize::from(tape.num_temps) <= MAX_TEMPS - 4);
        let fused_muls = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS)
            .count();
        let fused_madd = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MADD)
            .count();
        assert_eq!(
            (fused_muls, fused_madd),
            (1, 8),
            "one mul tap and eight madd taps fuse"
        );
        let uv_path = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
        assert_eq!(
            uv_path, 8,
            "the eight shifted taps take the shifted-sample path"
        );
        assert_eq!(tape.uv_delta_count, 8, "all eight scalar UV offsets fit");
    }

    #[test]
    fn scalar_offset_preserves_negative_zero_and_signs() {
        let mut scalar = [0.0f32; MAX_UV_DELTAS];
        scalar[0] = -0.0;
        scalar[1] = 2.0;
        let base = Lane16::splat_f32(-0.0);
        let out = apply_scalar_offset(base, 0, &scalar);
        assert_eq!(
            bits(out),
            bits(base),
            "no-delta must not turn -0.0 into +0.0"
        );
        let plus = apply_scalar_offset(Lane16::splat_f32(1.0), 1, &scalar);
        let minus = apply_scalar_offset(Lane16::splat_f32(1.0), 1 | 8, &scalar);
        assert_eq!(plus.to_array()[0], 3.0);
        assert_eq!(minus.to_array()[0], -1.0);
    }

    #[test]
    fn temp_uv_delta_takes_the_general_path_and_matches_the_vm() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  float dx = max(v_uv.x, 0.25);
  float dy = min(v_uv.y, 0.75);
  vec4 t = texture2D(u_tex, v_uv + vec2(dx, dy)) * 0.5;
  gl_FragColor = vec4(t.rgb, 1.0);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let mut deltas = UvDeltas::none();
        deltas.resolve_into(&tape, &[0.0; 8]);
        assert!(
            !deltas.all_scalar,
            "a temp offset must not use the scalar fast path"
        );
        assert!(
            tape.uv_delta_count > 0,
            "the temp offset still fuses as a UV delta"
        );
    }

    #[test]
    fn more_than_max_samples_stays_on_the_vm() {
        let mut fs = String::from(
            "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_a;\n\
             void main() {\n  vec4 s = vec4(0.0);\n",
        );
        for k in 0..u32::from(MAX_TAPE_SAMPLES) + 1 {
            fs.push_str(&format!(
                "  s += texture2D(u_a, v_uv + vec2({:.2}, 0.0)) * 0.1;\n",
                k as f32 * 0.01
            ));
        }
        fs.push_str("  gl_FragColor = s;\n}\n");
        let prog = program(VS_UV, &fs);
        assert_eq!(
            recognize(&prog, true),
            None,
            "{} taps exceed the sample cap",
            u32::from(MAX_TAPE_SAMPLES) + 1
        );
    }

    #[test]
    fn micro_tape_never_matches_unsupported_bodies() {
        const VS_N: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
varying vec3 v_normal;
void main() { v_normal = a_normal; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        // `discard` and unsupported builtins keep the VM.
        let discard = program(
            VS_N,
            "precision highp float;\nvarying vec3 v_normal;\nuniform float u_k;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  if (d * u_k < 0.2) discard;\n  gl_FragColor = vec4(n * d, 1.0);\n}",
        );
        assert_eq!(recognize(&discard, true), None, "discard must not match");
        let frag_coord = program(
            VS_N,
            "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = vec4(n * gl_FragCoord.x, 1.0);\n}",
        );
        assert!(
            matches!(
                recognize(&frag_coord, true),
                Some(NativeFragKernel::Micro(_))
            ),
            "gl_FragCoord.x matches the tape"
        );
        let frag_coord_z = program(
            VS_N,
            "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = vec4(n * gl_FragCoord.z, 1.0);\n}",
        );
        assert_eq!(
            recognize(&frag_coord_z, true),
            None,
            "gl_FragCoord.z must not match"
        );
        // Two taps now share the micro tape; their parity is covered by the blur9 test.
        let two_taps = program(
            VS_UV,
            "precision highp float;\nuniform sampler2D u_a;\nuniform sampler2D u_b;\nvarying vec2 v_uv;\nvoid main() { gl_FragColor = texture2D(u_a, v_uv) * texture2D(u_b, v_uv); }",
        );
        assert!(
            matches!(recognize(&two_taps, true), Some(NativeFragKernel::Micro(_))),
            "two taps match the tape"
        );
        // Math the tape cannot reproduce exactly: `tan`, `textureCube`.
        let tan = program(
            VS_N,
            "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  gl_FragColor = vec4(n * tan(d), 1.0);\n}",
        );
        assert_eq!(recognize(&tan, true), None, "tan must not match");
        let smooth = program(
            VS_N,
            "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  gl_FragColor = vec4(n * smoothstep(0.1, 0.9, d), 1.0);\n}",
        );
        let smooth_kernel = recognize(&smooth, true).expect("smoothstep matches the tape");
        assert!(matches!(smooth_kernel, NativeFragKernel::Micro(_)));
        check_kernel_parity(&smooth, &smooth_kernel, 64);
        let cube = program(
            VS_N,
            "precision highp float;\nuniform samplerCube u_c;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = textureCube(u_c, n) * n.x;\n}",
        );
        assert_eq!(recognize(&cube, true), None, "textureCube must not match");
        // A body that reads a slot the batch does not carry falls back instead of reading zero.
        let prog = program(AQ_VS, AQ_FS_FOG);
        let kernel = recognize(&prog, true).expect("recognized");
        let short = vec![Lane16::zero(); 2];
        let mut outs = [[Lane16::zero(); 4]; 1];
        assert!(!kernel.eval_color(
            &short,
            &[],
            &NullSampler,
            Lane16::all_ones(),
            &mut outs,
            &mut [Lane16::zero(); 32],
        ));
    }

    #[test]
    fn sample_temp_read_later_stays_unfused_and_matches_the_vm() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  vec4 t = texture2D(u_tex, v_uv);
  vec4 a = t * 0.5;
  gl_FragColor = vec4(a.rgb, t.a);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == K_SAMPLE2D),
            "sample must stay unfused"
        );
        assert!(
            !ops.iter()
                .any(|op| matches!(op.kind() & 0x1f, K_SAMPLE2D_MULS | K_SAMPLE2D_MADD)),
            "a later read of the sample temp forbids fusion"
        );
    }

    #[test]
    fn lit_sphere_fuses_norm3_and_dot3_ops() {
        let prog = program(VS_LIT, FS_LIT);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert_eq!(
            tape.len, 11,
            "lit_sphere fuses sub/norm3 and dot3/max pairs"
        );
        let ops = &tape.ops[..tape.len as usize];
        let norm3_bin = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_NORM3_BIN)
            .count();
        let dot3_max = ops
            .iter()
            .filter(|op| op.kind() & 0x1f == K_DOT3_MAX)
            .count();
        assert_eq!((norm3_bin, dot3_max), (3, 2));
    }

    #[test]
    fn shifted_sample_matches_vm_when_offset_is_also_read() {
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec2 u_off;
varying vec2 v_uv;
void main() {
  vec2 uv = vec2(v_uv.x + u_off.x, v_uv.y + u_off.y);
  vec4 t = texture2D(u_tex, uv) * 0.5;
  gl_FragColor = vec4(t.rgb, uv.x);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS),
            "the sample and weight still fuse when the offset temp is read later"
        );
    }

    fn scalar_raw(kind: u8, dst: u16, a: RVal, b: RVal) -> RawOp {
        RawOp {
            kind,
            width: 1,
            dst,
            lanes: 1,
            a: [a, RVal::Unused, RVal::Unused, RVal::Unused],
            b: [b, RVal::Unused, RVal::Unused, RVal::Unused],
            c: [RVal::Unused; 4],
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        }
    }

    fn fused_sample_raw(dst: u16, u: RVal, v: RVal) -> RawOp {
        RawOp {
            kind: K_SAMPLE2D_MULS,
            width: 3,
            dst,
            lanes: 3,
            a: [u, RVal::Unused, RVal::Unused, RVal::Unused],
            b: [v, RVal::Unused, RVal::Unused, RVal::Unused],
            c: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        }
    }

    #[test]
    fn single_use_uv_offset_fuses_into_the_sample() {
        let out_vals = [RVal::Unused; 4];
        let mut raw = vec![
            scalar_raw(K_ADD, 10, RVal::Input(0), RVal::Uniform(0)),
            fused_sample_raw(12, RVal::Temp(10), RVal::Input(1)),
        ];
        fuse_uv_offsets(&mut raw, &out_vals);
        assert_eq!(raw.len(), 1, "the dead offset op is dropped");
        assert_eq!(raw[0].a()[0], RVal::Input(0));
        assert_eq!(raw[0].b()[0], RVal::Input(1));
        assert_eq!(raw[0].du, RVal::Uniform(0));
        assert_eq!(raw[0].dv, RVal::Unused);
        assert_eq!(raw[0].imm & UV_PATH_BIT, UV_PATH_BIT);
        assert_eq!(raw[0].imm & 8, 0, "an add offset has no subtract bit");
    }

    #[test]
    fn overwritten_offset_base_does_not_fuse() {
        let out_vals = [RVal::Unused; 4];
        let reload = RawOp {
            kind: K_LOAD,
            width: 1,
            dst: 5,
            lanes: 1,
            a: [RVal::Input(0), RVal::Unused, RVal::Unused, RVal::Unused],
            b: [RVal::Unused; 4],
            c: [RVal::Unused; 4],
            d: [RVal::Unused; 4],
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        };
        let mut raw = vec![
            scalar_raw(K_ADD, 10, RVal::Temp(5), RVal::Uniform(0)),
            reload,
            fused_sample_raw(12, RVal::Temp(10), RVal::Input(1)),
        ];
        fuse_uv_offsets(&mut raw, &out_vals);
        let sample = raw
            .iter()
            .find(|op| matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD))
            .expect("sample stays");
        assert_eq!(
            sample.a()[0],
            RVal::Temp(10),
            "a clobbered base forbids fusion"
        );
        assert_eq!(sample.du, RVal::Unused);
        assert_eq!(sample.imm & UV_PATH_BIT, 0);
    }

    #[test]
    fn eight_distinct_uv_deltas_fuse_into_shifted_samples() {
        let out_vals = [RVal::Unused; 4];
        let mut raw = Vec::new();
        for k in 0..8u16 {
            let pair = k % 4;
            let kind = if k < 4 { K_ADD } else { K_SUB };
            raw.push(scalar_raw(
                kind,
                10 + 2 * k,
                RVal::Input(0),
                RVal::Uniform(2 * pair),
            ));
            raw.push(scalar_raw(
                kind,
                11 + 2 * k,
                RVal::Input(1),
                RVal::Uniform(2 * pair + 1),
            ));
            raw.push(fused_sample_raw(
                40,
                RVal::Temp(10 + 2 * k),
                RVal::Temp(11 + 2 * k),
            ));
        }
        fuse_uv_offsets(&mut raw, &out_vals);
        assert_eq!(raw.len(), 8, "all sixteen offset ops are dropped");
        assert!(
            raw.iter().all(|op| op.imm & UV_PATH_BIT != 0),
            "all eight samples fuse"
        );
        assert!(raw
            .iter()
            .all(|op| op.du != RVal::Unused && op.dv != RVal::Unused));
    }

    #[test]
    fn more_than_eight_distinct_uv_deltas_stay_unfused() {
        let out_vals = [RVal::Unused; 4];
        let mut raw = Vec::new();
        for k in 0..8u16 {
            let pair = k % 4;
            let kind = if k < 4 { K_ADD } else { K_SUB };
            raw.push(scalar_raw(
                kind,
                10 + 2 * k,
                RVal::Input(0),
                RVal::Uniform(2 * pair),
            ));
            raw.push(scalar_raw(
                kind,
                11 + 2 * k,
                RVal::Input(1),
                RVal::Uniform(2 * pair + 1),
            ));
            raw.push(fused_sample_raw(
                40,
                RVal::Temp(10 + 2 * k),
                RVal::Temp(11 + 2 * k),
            ));
        }
        raw.push(scalar_raw(K_ADD, 30, RVal::Input(0), RVal::Uniform(8)));
        raw.push(fused_sample_raw(41, RVal::Temp(30), RVal::Input(1)));
        fuse_uv_offsets(&mut raw, &out_vals);
        let unfused = raw
            .iter()
            .filter(|op| {
                matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) && op.imm & UV_PATH_BIT == 0
            })
            .count();
        assert_eq!(
            unfused, 1,
            "the ninth distinct delta leaves its sample unfused"
        );
    }

    #[test]
    fn zero_delta_sentinel_shares_one_delta_slot() {
        let out_vals = [RVal::Unused; 4];
        let mut raw = Vec::new();
        for k in 0..8u16 {
            raw.push(scalar_raw(K_ADD, 10 + k, RVal::Input(0), RVal::Uniform(k)));
            raw.push(fused_sample_raw(30, RVal::Temp(10 + k), RVal::Input(1)));
        }
        fuse_uv_offsets(&mut raw, &out_vals);
        let unfused = raw
            .iter()
            .filter(|op| {
                matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) && op.imm & UV_PATH_BIT == 0
            })
            .count();
        assert_eq!(
            unfused, 1,
            "the no-delta sentinel leaves room for seven real deltas"
        );
    }

    const FS_SINGLE_USE_TEX: &str = r#"precision mediump float;
varying vec2 v_uv;
uniform sampler2D uTex;
uniform vec2 uUvScale;
uniform vec4 uTint;
void main() {
  gl_FragColor = texture2D(uTex, v_uv * uUvScale) * uTint;
}
"#;

    #[test]
    fn single_use_sources_skip_hoist_and_match_the_vm() {
        let prog = program(VS_UV, FS_SINGLE_USE_TEX);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert_eq!(
            ops.len(),
            3,
            "single-use textured multiply needs no hoist loads"
        );
        assert!(
            ops.iter().all(|op| op.kind() & 0x1f != K_LOAD),
            "single-use sources must not hoist"
        );
        assert!(
            tape.num_temps <= 16,
            "without hoisting the tape fits the 16-temp file"
        );
        // Negative control: repeated sources still hoist and stay bit-exact.
        const FS_REUSED: &str = r#"precision mediump float;
varying vec2 v_uv;
uniform vec4 uTint;
void main() {
  float k = v_uv.x * uTint.x + v_uv.y;
  gl_FragColor = vec4(v_uv.x * k, v_uv.y * k, uTint.y * k, uTint.w);
}
"#;
        let reused = program(VS_UV, FS_REUSED);
        let kernel = parity_compiled(&reused, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == K_LOAD),
            "reused sources still hoist"
        );
    }

    #[test]
    fn aquarium_water_tape_skips_hoist_and_matches_the_vm() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
out vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = vec4(aPos.xy, 0.0, 1.0);
}
"#;
        const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uWaterTex;
uniform vec4 uTint;
out vec4 fragColor;
void main() {
  vec4 t = texture(uWaterTex, vUv * vec2(4.0, 3.0));
  fragColor = vec4(t.rgb * uTint.rgb, uTint.a);
}
"#;
        let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().all(|op| op.kind() & 0x1f != K_LOAD),
            "water reads each source once"
        );
        assert!(tape.num_temps <= 16);
    }

    #[test]
    fn vector_and_scalar_arith_ops_match_the_vm() {
        const FS: &str = r#"precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  vec4 v = vec4(v_uv, u_a.x, 1.0);
  vec4 w = u_b - v;
  vec3 c = (v.xyz + w.xyz) * u_a.xyz;
  float k = v_uv.x - u_b.y;
  gl_FragColor = vec4(c, k);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        for kind in [K_VSUB, K_VADD, K_VMUL, K_SUB] {
            assert!(
                ops.iter().any(|op| op.kind() & 0x1f == kind),
                "arithmetic op {kind} must be present"
            );
        }
    }

    #[test]
    fn scalar_add_mul_and_muladd_match_the_vm() {
        const FS: &str = r#"precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  float s = v_uv.x + u_a.x;
  float t = s * u_a.y;
  float u = t * u_a.z + u_b.w;
  gl_FragColor = vec4(t, u, s, 1.0);
}
"#;
        let prog = program(VS_UV, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        for kind in [K_ADD, K_MUL, K_MULADD] {
            assert!(
                ops.iter().any(|op| op.kind() & 0x1f == kind),
                "op {kind} must be present"
            );
        }
    }

    #[test]
    fn norm3_and_dot3_scalar_and_temp_sources_match_the_vm() {
        const FS: &str = r#"precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uDir;
void main() {
  vec3 n = normalize(vNormal);
  vec3 c = normalize(vec3(0.3, 0.7, 0.6));
  vec3 d = normalize(uDir - vWorld);
  float diff = max(dot(n, c), 0.0);
  float lit = max(dot(d, uDir), diff);
  gl_FragColor = vec4(n * diff + d * lit, 1.0);
}
"#;
        let prog = program(VS_LIT, FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        for kind in [K_NORM3, K_NORM3_BIN, K_DOT3_MAX] {
            assert!(
                ops.iter().any(|op| op.kind() & 0x1f == kind),
                "normalize/dot op {kind} must be present"
            );
        }
    }

    const SPRITE_VS: &str = r#"precision highp float;
attribute vec2 aPos;
attribute vec2 aUv;
attribute vec4 aColor;
varying vec2 vUv;
varying vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;

    const SPRITE_FS: &str = r#"precision highp float;
varying vec2 vUv;
varying vec4 vColor;
uniform sampler2D uSprite;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float r = length(p);
  float edge = max(fwidth(r), 0.001);
  float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
  vec4 tex = texture2D(uSprite, vUv);
  float glow = 0.8 + 0.2 * sin(gl_FragCoord.x * 0.05 + gl_FragCoord.y * 0.04);
  vec3 col = vColor.rgb * tex.rgb * glow;
  gl_FragColor = vec4(col, vColor.a) * alpha;
}"#;

    /// Runs a tape carrying screen-space ops against the VM on full and partial masks at
    /// both derivative scales, comparing every active lane bit for bit.
    fn parity_aux_masks(
        prog: &CompiledProgram,
        frag_x: Lane16,
        frag_y: Lane16,
        masks: &[Lane16],
    ) -> NativeFragKernel {
        let kernel = recognize(prog, true).expect("recognized");
        assert!(
            matches!(kernel, NativeFragKernel::Micro(_)),
            "expected a micro tape"
        );
        let sampler = GradientSampler;
        let mut rng = Rng(0x51ed_270b);
        let uniforms = uniforms_for(prog, &mut rng);
        let inputs = inputs_for(prog, &mut rng);
        let builtins = FragmentBuiltins {
            frag_coord_x: frag_x,
            frag_coord_y: frag_y,
            frag_coord_z: Lane16::zero(),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        for deriv_scale in [1.0f32, 0.5] {
            let aux = TapeAux {
                frag_x: &frag_x.0,
                frag_y: &frag_y.0,
                deriv_scale,
            };
            for &active in masks {
                let mut vm = ShaderVm::new();
                vm.set_deriv_scale(deriv_scale);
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
                assert!(kernel.eval_color_ctx(
                    &inputs,
                    &uniforms,
                    &sampler,
                    active,
                    &mut native_out,
                    &mut [Lane16::zero(); 32],
                    Some(&aux),
                ));
                let active_bits = lane16_bits(active);
                for ch in 0..4 {
                    let native = bits(native_out[0][ch]);
                    let expected = bits(vm_out[0][ch]);
                    for lane in 0..16 {
                        if active_bits & (1 << lane) != 0 {
                            assert_eq!(
                                native[lane], expected[lane],
                                "channel {ch} lane {lane} scale {deriv_scale}"
                            );
                        }
                    }
                }
            }
        }
        kernel
    }

    #[test]
    fn sprite_batch_shader_is_a_micro_tape_and_matches_the_vm() {
        let prog = compile_and_link(
            SPRITE_VS,
            SPRITE_FS,
            GlApi::WebGl1,
            &[("aPos".into(), 0), ("aUv".into(), 1), ("aColor".into(), 2)],
        )
        .expect("SPRITE_FS compiles and links");
        assert!(prog.fs.uses_explicit_derivatives(), "fwidth is detected");
        assert!(prog.fs.reflection.needs_quad_neighbours);
        let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
        let frag_y = Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5));
        let masks = [
            Lane16::all_ones(),
            mask_from_bits(0x3653),
            mask_from_bits(0x00F0),
            mask_from_bits(0x0F0F),
        ];
        let kernel = parity_aux_masks(&prog, frag_x, frag_y, &masks);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
        assert!(tape.num_temps <= 16, "sprite tape temps={}", tape.num_temps);
        let ops = &tape.ops[..tape.len as usize];
        for code in [EXT_FRAG_X, EXT_FRAG_Y, EXT_FWIDTH, EXT_SIN] {
            assert!(
                ops.iter().any(|op| {
                    (op.kind() & 0x80 != 0 && op.c() == code)
                        || (code == EXT_SIN && op.kind() == K_MULADD_SIN)
                }),
                "missing extension op {code}"
            );
        }
        let sampler = GradientSampler;
        let mut rng = Rng(0x1234_5678);
        let uniforms = uniforms_for(&prog, &mut rng);
        let inputs = inputs_for(&prog, &mut rng);
        let mut ignored = [[Lane16::zero(); 4]; 1];
        assert!(
            !kernel.eval_color(
                &inputs,
                &uniforms,
                &sampler,
                Lane16::all_ones(),
                &mut ignored,
                &mut [Lane16::zero(); 32],
            ),
            "a tape needing fragment builtins must reject a missing aux context"
        );
    }

    #[test]
    fn derivative_tape_ops_match_the_vm_across_scales() {
        const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  vec2 d = dFdx(v_uv) + dFdy(v_uv);
  gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb + d.x, 1.0);
}
"#;
        let prog = program(VS, FS);
        assert!(prog.fs.uses_explicit_derivatives(), "dFdx must be detected");
        let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
        let frag_y = Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5));
        let masks = [Lane16::all_ones(), mask_from_bits(0x3653)];
        let kernel = parity_aux_masks(&prog, frag_x, frag_y, &masks);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        for code in [EXT_DFDX, EXT_DFDY] {
            assert!(
                ops.iter().any(|op| op.kind() & 0x80 != 0 && op.c() == code),
                "missing derivative op {code}"
            );
        }
    }

    const BUMP_VS: &str = r#"precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec3 aTangent;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
void main() {
  vNormal = normalize(uNormalMat * aNormal);
  vTangent = normalize(uNormalMat * aTangent);
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vUv = aUv * 2.0;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;

    const BUMP_FS: &str = r#"precision highp float;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
void main() {
  vec3 N = normalize(vNormal);
  vec3 T = normalize(vTangent - N * dot(N, vTangent));
  vec3 B = cross(N, T);
  vec3 nt = texture2D(uNormalMap, vUv).xyz * 2.0 - 1.0;
  vec3 Np = normalize(T * nt.x + B * nt.y + N * nt.z);
  vec3 albedo = texture2D(uAlbedo, vUv).rgb;
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(Np, L), 0.0);
  float spec = pow(max(dot(Np, H), 0.0), 64.0);
  vec3 col = albedo * (0.15 + 0.85 * diff) + vec3(1.0, 0.95, 0.85) * spec * 0.9;
  gl_FragColor = vec4(col, 1.0);
}"#;

    const CLIP_FRUSTUM_VS: &str = r#"precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
void main() {
  vWorld = aPos;
  vNormal = uNormalMat * aNormal;
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;

    const CLIP_FRUSTUM_FS: &str = r#"precision mediump float;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  float diff = max(dot(N, L), 0.0);
  float stripe = 0.75 + 0.25 * sin(vUv.x * 20.0) * cos(vUv.y * 20.0);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) * stripe;
  gl_FragColor = vec4(col + vec3(0.05 * abs(vWorld.x), 0.0, 0.0), 1.0);
}"#;

    #[test]
    fn bump_pbr_with_cross3_stays_on_the_vm() {
        let prog = program(BUMP_VS, BUMP_FS);
        assert_eq!(
            recognize_opts(&prog, true, true),
            None,
            "cross3 stays on the packed VM instead of the wide outlined tape"
        );
    }

    #[test]
    fn clip_frustum_is_a_micro_tape_and_matches_the_vm() {
        let prog = program(CLIP_FRUSTUM_VS, CLIP_FRUSTUM_FS);
        let kernel = parity_compiled(&prog, 64);
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
        let ops = &tape.ops[..tape.len as usize];
        for code in [EXT_COS, EXT_ABS] {
            assert!(
                ops.iter().any(|op| {
                    (op.kind() & 0x80 != 0 && op.c() == code)
                        || (code == EXT_COS && op.kind() == K_EXT && op.c() == EXT_MUL_COS)
                }),
                "missing extension op {code}"
            );
        }
    }

    #[test]
    fn sprite_batch_tape_fuses_chained_ops() {
        let prog = compile_and_link(
            SPRITE_VS,
            SPRITE_FS,
            GlApi::WebGl1,
            &[("aPos".into(), 0), ("aUv".into(), 1), ("aColor".into(), 2)],
        )
        .expect("sprite links");
        let kernel = recognize(&prog, true).expect("sprite recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        let fused = |base: u8| {
            ops.iter()
                .any(|op| op.kind() & 0x80 != 0 && op.kind() & 0x1f == base)
        };
        assert!(fused(K_VSUB), "vUv * 2.0 - 1.0 fuses into one op");
        assert!(
            fused(K_SQRT),
            "length(p) fuses the multiply, multiply-add and root"
        );
        assert!(
            fused(K_CLAMP),
            "clamp((1 - r) / edge, 0, 1) fuses into one op"
        );
        assert!(fused(K_VMUL), "the chained vector-scalar multiplies fuse");
    }

    #[test]
    fn sin_lane16_fast_path_matches_the_reference() {
        let v = Lane16::from_array([
            0.0,
            -0.0,
            1e-8,
            -1e-8,
            0.5,
            -1.0,
            2.0,
            -2.0,
            3.141_592_7,
            100.0,
            65_535.5,
            -65_535.5,
            65_536.0,
            -65_536.0,
            1.25,
            -3.5,
        ]);
        assert_eq!(
            bits(sin_lane16(v)),
            bits(v.sin()),
            "in-range lanes share the fast path"
        );
        let slow = Lane16::from_array([
            65_537.0,
            -65_537.0,
            f32::NAN,
            f32::INFINITY,
            0.0,
            -0.0,
            1.0,
            -1.0,
            2.0,
            -2.0,
            3.0,
            -3.0,
            4.0,
            -4.0,
            5.0,
            -5.0,
        ]);
        assert_eq!(
            bits(sin_lane16(slow)),
            bits(slow.sin()),
            "out-of-range lanes stay exact"
        );
        let mut rng = Rng(0x243f_6a88);
        for _ in 0..64 {
            let v = Lane16::from_array(core::array::from_fn(|_| rng.f32() * 16_384.0));
            assert_eq!(bits(sin_lane16(v)), bits(v.sin()));
        }
    }

    #[test]
    fn cos_lane16_fast_path_matches_the_reference() {
        let v = Lane16::from_array([
            0.0,
            -0.0,
            1e-8,
            -1e-8,
            0.5,
            -1.0,
            2.0,
            -2.0,
            3.141_592_7,
            100.0,
            65_535.5,
            -65_535.5,
            65_536.0,
            -65_536.0,
            1.25,
            -3.5,
        ]);
        assert_eq!(
            bits(cos_lane16(v)),
            bits(v.cos()),
            "in-range lanes share the fast path"
        );
        let slow = Lane16::from_array([
            65_537.0,
            -65_537.0,
            f32::NAN,
            f32::INFINITY,
            0.0,
            -0.0,
            1.0,
            -1.0,
            2.0,
            -2.0,
            3.0,
            -3.0,
            4.0,
            -4.0,
            5.0,
            -5.0,
        ]);
        assert_eq!(
            bits(cos_lane16(slow)),
            bits(slow.cos()),
            "out-of-range lanes stay exact"
        );
        let mut rng = Rng(0x243f_6a88);
        for _ in 0..64 {
            let v = Lane16::from_array(core::array::from_fn(|_| rng.f32() * 16_384.0));
            assert_eq!(bits(cos_lane16(v)), bits(v.cos()));
        }
    }

    #[test]
    fn maplibre_unused_ubo_prelude_is_a_micro_tape_and_matches_the_vm() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
void main() { gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        const FS: &str = r#"#version 300 es
precision mediump float;
layout(std140) uniform ProjectionUBO {
  highp mat4 u_projection_matrix;
  highp mat4 u_projection_fallback_matrix;
  highp vec4 u_projection_tile_mercator_coords;
  highp vec4 u_projection_clipping_plane;
  highp vec4 u_projection_tile_origin;
  highp vec2 u_projection_tile_origin_position;
  highp float u_projection_transition;
  highp int u_projection_clip_antimeridian;
};
layout(std140) uniform FrameUBO {
  highp vec2 u_units_to_pixels;
  highp vec2 u_world_size;
  highp float u_camera_to_center_distance;
  highp float u_symbol_fade_change;
  highp float u_aspect_ratio;
  highp float u_device_pixel_ratio;
  highp vec2 u_viewport_size;
  highp vec2 u_pixel_extrude_scale;
  highp float u_pitch;
};
uniform vec4 u_color;
uniform float u_opacity;
out highp vec4 fragColor;
void main() { fragColor = u_color * u_opacity; }
"#;
        let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
        let offset = prog
            .uniforms
            .iter()
            .find(|u| u.name == "u_color")
            .and_then(|u| u.fs_offset)
            .expect("u_color offset");
        assert!(
            offset >= 64,
            "u_color sits at slot {offset} past the six-bit field"
        );
        let kernel = super::super::recognize_fast_kernel(&prog, true, true)
            .expect("unused std140 blocks must not block recognition");
        assert!(matches!(kernel, NativeFragKernel::Micro(_)));
        check_kernel_parity(&prog, &kernel, 64);
    }

    fn bloom_blur_program(pairs: u32) -> CompiledProgram {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        let fs = format!(
            r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D colorTexture;
uniform vec2 invSize;
uniform vec2 direction;
uniform float centerWeight;
uniform float gaussianOffsets[{pairs}];
uniform float gaussianWeights[{pairs}];
out vec4 fragColor;
void main() {{
  vec3 diffuseSum = texture(colorTexture, vUv).rgb * centerWeight;
  for (int i = 0; i < {pairs}; i++) {{
    vec2 uvOffset = direction * invSize * gaussianOffsets[i];
    vec3 sample1 = texture(colorTexture, vUv + uvOffset).rgb;
    vec3 sample2 = texture(colorTexture, vUv - uvOffset).rgb;
    diffuseSum += (sample1 + sample2) * gaussianWeights[i];
  }}
  fragColor = vec4(diffuseSum, 1.0);
}}
"#
        );
        compile_and_link(VS, &fs, GlApi::WebGl2, &[]).expect("bloom blur links")
    }

    #[test]
    fn threejs_unreal_bloom_blurs_are_micro_tapes_and_match_the_vm() {
        for (pairs, taps) in [(7u32, 15usize), (11u32, 23usize)] {
            let prog = bloom_blur_program(pairs);
            let kernel = super::super::recognize_fast_kernel(&prog, true, true)
                .unwrap_or_else(|| panic!("{taps}-tap blur must be recognized"));
            let NativeFragKernel::Micro(tape) = kernel else {
                unreachable!()
            };
            assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
            assert!(usize::from(tape.num_temps) <= MAX_TEMPS);
            let samples = tape.ops[..usize::from(tape.len)]
                .iter()
                .filter(|op| {
                    matches!(
                        op.kind() & 0x1f,
                        K_SAMPLE2D | K_SAMPLE2D_MULS | K_SAMPLE2D_MADD
                    )
                })
                .count();
            assert_eq!(samples, taps, "{taps}-tap blur keeps every tap");
            check_kernel_parity(&prog, &kernel, 64);
        }
    }

    #[test]
    fn micro_tape_benchmark() {
        if cfg!(debug_assertions) {
            return;
        }
        let cases: [(&str, &str, &str); 3] = [
            ("const_only", VS_LIT, "precision highp float;\nuniform vec3 uBaseColor;\nvoid main() { gl_FragColor = vec4(uBaseColor, 1.0); }"),
            ("lit_sphere_3d", VS_LIT, FS_LIT),
            ("diffuse_fog", AQ_VS, AQ_FS_FOG),
        ];
        for (name, vs, fs) in cases {
            let prog = program(vs, fs);
            let kernel = recognize(&prog, true).expect("recognized");
            let sampler = GradientSampler;
            let mut rng = Rng(0x2545_f491);
            let uniforms = uniforms_for(&prog, &mut rng);
            let inputs = inputs_for(&prog, &mut rng);
            let mut vm = ShaderVm::new();
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let b = builtins();
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            let mut native_out = [[Lane16::zero(); 4]; 1];
            let active = Lane16::all_ones();
            const BATCHES: u32 = 200_000;
            let start = std::time::Instant::now();
            for _ in 0..BATCHES {
                vm.exec_fragment(
                    &prog.fs,
                    &uniforms,
                    &sampler,
                    &b,
                    &inputs,
                    active,
                    &mut vm_out,
                );
            }
            let vm_time = start.elapsed();
            let start = std::time::Instant::now();
            for _ in 0..BATCHES {
                let ran = kernel.eval_color(
                    &inputs,
                    &uniforms,
                    &sampler,
                    active,
                    &mut native_out,
                    &mut [Lane16::zero(); 32],
                );
                core::hint::black_box(ran);
            }
            let native_time = start.elapsed();
            let ops = match kernel {
                NativeFragKernel::Micro(t) => t.len,
                _ => 0,
            };
            println!(
                "{name} ({ops} ops): vm {vm_time:?} native {native_time:?} speedup {:.2}x",
                vm_time.as_secs_f64() / native_time.as_secs_f64()
            );
        }
    }

    #[test]
    fn corpus_target_shaders_are_micro_tapes_and_match_the_vm() {
        const VS_UV2: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        const ACES_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  fragColor = vec4(aces(texture(uTex, vUv).rgb), 1.0);
}
"#;
        const FXAA_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform vec2 uTexel;
out vec4 fragColor;
float luma(vec3 c) {
  return dot(c, vec3(0.299, 0.587, 0.114));
}
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  vec2 t = uTexel;
  vec3 rgbM = texture(uScene, vUv).rgb;
  vec3 rgbNW = texture(uScene, vUv + vec2(-t.x, -t.y)).rgb;
  vec3 rgbNE = texture(uScene, vUv + vec2(t.x, -t.y)).rgb;
  vec3 rgbSW = texture(uScene, vUv + vec2(-t.x, t.y)).rgb;
  vec3 rgbSE = texture(uScene, vUv + vec2(t.x, t.y)).rgb;
  float lM = luma(rgbM);
  float lNW = luma(rgbNW);
  float lNE = luma(rgbNE);
  float lSW = luma(rgbSW);
  float lSE = luma(rgbSE);
  float lMin = min(lM, min(min(lNW, lNE), min(lSW, lSE)));
  float lMax = max(lM, max(max(lNW, lNE), max(lSW, lSE)));
  float range = lMax - lMin;
  vec3 col = rgbM;
  if (range >= max(0.0312, lMax * 0.125)) {
    float edgeH = abs(lNW + lNE - 2.0 * lM) + abs(lNW - lNE) * 0.5;
    float edgeV = abs(lNW + lSW - 2.0 * lM) + abs(lNW - lSW) * 0.5;
    vec2 dir;
    if (edgeH > edgeV) {
      dir = vec2(0.0, 1.0);
    } else {
      dir = vec2(1.0, 0.0);
    }
    float l1 = luma(texture(uScene, vUv + dir * t * 1.5).rgb);
    float l2 = luma(texture(uScene, vUv - dir * t * 1.5).rgb);
    float toward = l1 - l2;
    float offset = clamp(toward / (abs(toward) + range + 0.0001), -1.0, 1.0) * 1.5;
    vec3 rgbA = texture(uScene, vUv + dir * t * offset).rgb;
    float edgeBlend = smoothstep(0.0, 0.25, range);
    col = mix(rgbM, rgbA, 0.75 * edgeBlend);
  }
  col = aces(col * 1.25);
  col = pow(col, vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}
"#;
        const MSDF_UI_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vLocal;
in vec2 vHalf;
in float vRadius;
in vec4 vColor;
out vec4 fragColor;
void main() {
  vec2 scale = vec2(800.0 / 600.0, 1.0);
  vec2 p = vLocal * vHalf * scale;
  vec2 ext = vHalf * scale;
  float r = min(vRadius, min(ext.x, ext.y));
  vec2 q = abs(p) - (ext - vec2(r));
  float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
  float aa = max(fwidth(d), 0.0005);
  float alpha = 1.0 - smoothstep(-aa, aa, d);
  float border = smoothstep(-aa * 3.0, -aa, d) * (1.0 - smoothstep(-aa, 0.0, d));
  vec3 col = vColor.rgb + vec3(0.22, 0.28, 0.38) * border;
  float a = alpha * vColor.a;
  fragColor = vec4(col * a, a);
}
"#;
        const MSDF_UI_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in vec2 aHalf;
layout(location = 3) in float aRadius;
layout(location = 4) in vec4 aColor;
out vec2 vLocal;
out vec2 vHalf;
out float vRadius;
out vec4 vColor;
void main() {
  vLocal = aLocal;
  vHalf = aHalf;
  vRadius = aRadius;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
        const MSDF_TEXT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
in vec4 vColor;
uniform sampler2D uAtlas;
out vec4 fragColor;
float median3(vec3 c) {
  return c.r + c.g + c.b - min(c.r, min(c.g, c.b)) - max(c.r, max(c.g, c.b));
}
void main() {
  vec3 m = texture(uAtlas, vUv).rgb;
  float sd = median3(m);
  float w = max(fwidth(sd), 0.0005);
  float alpha = smoothstep(0.5 - w, 0.5 + w, sd);
  float a = alpha * vColor.a;
  fragColor = vec4(vColor.rgb * a, a);
}
"#;
        const MSDF_TEXT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in vec4 aColor;
out vec2 vUv;
out vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
        const HEAT_SPLAT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vLocal;
in float vWeight;
out vec4 fragColor;
void main() {
  float r2 = dot(vLocal, vLocal);
  float g = exp(-r2 * 3.0);
  fragColor = vec4(g * vWeight, 0.0, 0.0, 0.0);
}
"#;
        const HEAT_SPLAT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in float aWeight;
out vec2 vLocal;
out float vWeight;
void main() {
  vLocal = aLocal;
  vWeight = aWeight;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
        const HEAT_DISPLAY_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uHeat;
uniform sampler2D uLut;
uniform float uScale;
out vec4 fragColor;
void main() {
  float t = clamp(texture(uHeat, vUv).r * uScale, 0.0, 1.0);
  vec3 col = texture(uLut, vec2(t, 0.5)).rgb;
  fragColor = vec4(col, 1.0);
}
"#;
        const TOON_MAIN_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uBaseColor;
uniform vec3 uRimColor;
uniform vec3 uLightDir;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightDir);
  vec3 V = normalize(uEye - vWorld);
  float ndl = max(dot(N, L), 0.0);
  float band = floor(ndl * 4.0 + 0.5) / 4.0;
  float ndv = max(dot(N, V), 0.0);
  float rim = smoothstep(0.55, 0.8, 1.0 - ndv);
  vec3 col = uBaseColor * (0.22 + 0.78 * band) + uRimColor * rim;
  fragColor = vec4(col, 1.0);
}
"#;
        const TOON_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}
"#;
        const UBO_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(std140) uniform Block0 {
  mat4 uMvp;
  vec4 uTint;
} b0;
layout(std140) uniform Block1 {
  mat4 uModel;
  vec4 uOffset;
} b1;
out vec4 vTint;
out vec2 vLocal;
void main() {
  vec4 world = b1.uModel * vec4(aPos, 0.0, 1.0) + b1.uOffset;
  gl_Position = b0.uMvp * world;
  vTint = b0.uTint;
  vLocal = aPos;
}
"#;
        const UBO_FS: &str = r#"#version 300 es
precision highp float;
struct Light {
  vec4 color;
  vec4 dir;
};
layout(std140) uniform Block2 {
  Light lights[2];
} b2;
layout(std140) uniform Block3 {
  vec4 weights[4];
} b3;
layout(std140) uniform Block4 {
  mat4 uProj;
} b4;
layout(std140) uniform Block5 {
  mat3 uNormalMat;
  vec4 uColor;
} b5;
layout(std140) uniform Block6 {
  vec2 uUvScale;
  vec4 uBias;
} b6;
layout(std140) uniform Block7 {
  vec4 uAccent;
} b7;
in vec4 vTint;
in vec2 vLocal;
out vec4 fragColor;
void main() {
  Light l0 = b2.lights[0];
  Light l1 = b2.lights[1];
  vec3 n = b5.uNormalMat * vec3(vLocal, 1.0);
  float wsum = b3.weights[0].x + b3.weights[1].y + b3.weights[2].z + b3.weights[3].w;
  vec3 proj = (b4.uProj * vec4(vLocal, 0.0, 1.0)).xyz;
  vec2 uv = vLocal * b6.uUvScale + b6.uBias.xy;
  float ndl = clamp(dot(n, l0.dir.xyz), 0.0, 1.0);
  float wave = fract(uv.x * 0.7 + proj.x * 0.25);
  vec3 col = vTint.rgb * b5.uColor.rgb * (0.35 + 0.65 * wsum)
           + l0.color.rgb * ndl * 0.6
           + l1.color.rgb * wave * 0.4
           + b7.uAccent.rgb * 0.25;
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
"#;
        let cases: [(&str, &str, &str); 5] = [
            ("aces", VS_UV2, ACES_FS),
            ("msdf_text", MSDF_TEXT_VS, MSDF_TEXT_FS),
            ("heat_splat", HEAT_SPLAT_VS, HEAT_SPLAT_FS),
            ("heat_display", VS_UV2, HEAT_DISPLAY_FS),
            ("toon_main", TOON_VS, TOON_MAIN_FS),
        ];
        for (name, vs, fs) in cases {
            let prog = compile_and_link(vs, fs, GlApi::WebGl2, &[]).expect("links");
            let kernel = recognize(&prog, true)
                .unwrap_or_else(|| panic!("{name} must be recognized as a native kernel"));
            assert!(
                matches!(kernel, NativeFragKernel::Micro(_)),
                "{name} must be a micro tape"
            );
            check_kernel_parity(&prog, &kernel, 64);
        }
        let ubo = compile_and_link(UBO_VS, UBO_FS, GlApi::WebGl2, &[]).expect("ubo links");
        assert_eq!(
            recognize_opts(&ubo, true, true),
            None,
            "setup-heavy UBO must stay on the VM"
        );
        let fxaa = compile_and_link(VS_UV2, FXAA_FS, GlApi::WebGl2, &[]).expect("fxaa links");
        assert_eq!(
            recognize_opts(&fxaa, true, true),
            None,
            "branching FXAA must stay on the VM"
        );
        let msdf_ui =
            compile_and_link(MSDF_UI_VS, MSDF_UI_FS, GlApi::WebGl2, &[]).expect("msdf ui links");
        assert_eq!(
            recognize_opts(&msdf_ui, true, true),
            None,
            "wide unfused MSDF UI must stay on the VM"
        );
    }

    #[test]
    fn branching_shaders_stay_on_the_vm() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        const TEX_FORMATS_PACKED_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uT0;
uniform sampler2D uT1;
uniform sampler2D uT2;
uniform sampler2D uT3;
uniform sampler2D uT4;
uniform sampler2D uT5;
uniform sampler2D uT6;
uniform sampler2D uT7;
out vec4 fragColor;
void main() {
  vec2 tile = vUv * vec2(4.0, 2.0);
  int col = int(floor(tile.x));
  int row = int(floor(tile.y));
  vec2 uv = fract(tile) * 3.0;
  vec4 c;
  if (row == 0) {
    if (col == 0) c = texture(uT0, uv);
    else if (col == 1) c = texture(uT1, uv);
    else if (col == 2) c = texture(uT2, uv);
    else c = texture(uT3, uv);
  } else {
    if (col == 0) c = texture(uT4, uv);
    else if (col == 1) c = texture(uT5, uv);
    else if (col == 2) c = texture(uT6, uv);
    else c = texture(uT7, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}"#;
        const TEX_WRAP_MIRRORED_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uS0;
uniform sampler2D uS1;
uniform sampler2D uS2;
uniform sampler2D uS3;
out vec4 fragColor;
void main() {
  vec2 uv = vUv * vec2(5.0, 4.0) + vec2(0.13, 0.27);
  vec4 c;
  if (vUv.x < 0.5) {
    if (vUv.y < 0.5) c = texture(uS0, uv);
    else c = texture(uS1, uv);
  } else {
    if (vUv.y < 0.5) c = texture(uS2, uv);
    else c = texture(uS3, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}"#;
        const FXAA_EARLY_EXIT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform vec2 uTexel;
out vec4 fragColor;
void main() {
  vec3 c = texture(uScene, vUv).rgb;
  float l = dot(c, vec3(0.299, 0.587, 0.114));
  if (l < 0.05) {
    fragColor = vec4(c, 1.0);
    return;
  }
  vec3 n = texture(uScene, vUv + uTexel).rgb;
  vec3 s = texture(uScene, vUv - uTexel).rgb;
  fragColor = vec4(mix(c, (n + s) * 0.5, 0.5), 1.0);
}"#;
        for (name, fs) in [
            ("tex-formats-packed", TEX_FORMATS_PACKED_FS),
            ("tex-wrap-mirrored", TEX_WRAP_MIRRORED_FS),
            ("fxaa-early-exit", FXAA_EARLY_EXIT_FS),
        ] {
            let prog = compile_and_link(VS, fs, GlApi::WebGl2, &[]).expect("links");
            assert_eq!(
                recognize_opts(&prog, true, true),
                None,
                "{name} must stay on the VM so untaken branches skip their samples"
            );
        }
    }

    #[test]
    fn vec_fmsub_select_un_and_scalar_transcendentals_match_the_vm() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
out vec4 fragColor;
void main() {
  vec3 a = vec3(vUv, 1.0) * 2.5 - vec3(0.1, 0.2, 0.3);
  vec3 b = vec3(vUv.y, vUv.x, 0.5) * 1.5 - vec3(0.4, 0.5, 0.6);
  vec3 r = vUv.x > 0.5 ? a : b;
  vec3 p = vec3(vUv.x + 0.5, vUv.y + 0.5, 0.75);
  vec3 e = exp2(p * 0.5);
  vec3 q = fract(sqrt(e));
  float s = exp2(vUv.x) + log2(vUv.y + 1.0);
  fragColor = vec4(r * 0.5 + q * 0.25, s * 0.5);
}
"#;
        let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
        let kernel = recognize(&prog, true).expect("synthetic ops recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        let has = |kind: u8, fused: bool| {
            ops.iter()
                .any(|op| op.kind() & 0x1f == kind && (op.kind() & 0x80 != 0) == fused)
        };
        assert!(has(K_VFMADDS, true), "VecFmsubS must be present");
        assert!(has(K_SELECT, true), "VecSelect must be present");
        assert!(
            ops.iter().any(|op| {
                op.kind() & 0x80 != 0 && matches!(op.c(), EXT_VEXP2 | EXT_VFRACT | EXT_VSQRT)
            }),
            "VecUn ops must be present"
        );
        assert!(
            ops.iter()
                .any(|op| op.kind() == K_EXT && matches!(op.c(), EXT_EXP2 | EXT_LOG2)),
            "scalar Exp2/Log2 must be present"
        );
        check_kernel_parity(&prog, &kernel, 64);
    }

    #[test]
    fn scalar_bin_helper_matches_lane16_ops_and_rejects_vectors() {
        let mut rng = Rng(0x9e37_79b9);
        let lane16 = |rng: &mut Rng| Lane16::from_array(core::array::from_fn(|_| rng.f32()));
        let mut base = [Lane16::zero(); MAX_TEMPS];
        for slot in &mut base {
            *slot = lane16(&mut rng);
        }
        let inputs = [lane16(&mut rng), lane16(&mut rng)];
        let uniforms = [rng.f32(), rng.f32()];
        let mut consts = [0.0f32; MAX_TAPE_CONSTS];
        consts[0] = rng.f32();
        consts[1] = rng.f32();
        let cases: [(u8, fn(Lane16, Lane16) -> Lane16); 6] = [
            (K_ADD, |a, b| a.add(b)),
            (K_SUB, |a, b| a.sub(b)),
            (K_MUL, |a, b| a.mul(b)),
            (K_DIV, |a, b| a.div(b)),
            (K_MAX, |a, b| a.max(b)),
            (K_MIN, |a, b| a.min(b)),
        ];
        for (kind, op) in cases {
            let mut regs = base;
            let opcode = MicroOp::new(kind, 9, 3, 7, 0);
            assert!(tape_scalar_bin(
                &mut regs, &opcode, &inputs, &uniforms, &consts
            ));
            assert_eq!(bits(regs[9]), bits(op(base[3], base[7])));
            let mut regs = base;
            let opcode = MicroOp::new(kind, 10, 192, 7, 0);
            assert!(tape_scalar_bin(
                &mut regs, &opcode, &inputs, &uniforms, &consts
            ));
            assert_eq!(
                bits(regs[10]),
                bits(op(Lane16::splat_f32(consts[0]), base[7]))
            );
            let mut regs = base;
            let opcode = MicroOp::new(kind, 11, 64, 128, 0);
            assert!(tape_scalar_bin(
                &mut regs, &opcode, &inputs, &uniforms, &consts
            ));
            assert_eq!(
                bits(regs[11]),
                bits(op(inputs[0], Lane16::splat_f32(uniforms[0])))
            );
            let mut regs = base;
            let opcode = MicroOp::new(kind | (1 << 5), 12, 3, 7, 0);
            assert!(!tape_scalar_bin(
                &mut regs, &opcode, &inputs, &uniforms, &consts
            ));
        }
        let mut regs = base;
        let opcode = MicroOp::new(K_MOV, 12, 3, 7, 0);
        assert!(!tape_scalar_bin(
            &mut regs, &opcode, &inputs, &uniforms, &consts
        ));
    }

    #[test]
    fn clamp_fusion_merges_max_then_min_when_the_max_dies() {
        let unused = [RVal::Unused; 4];
        let maxs = RawOp {
            kind: K_EXT,
            width: 3,
            dst: 2,
            lanes: 3,
            a: [RVal::Temp(0), RVal::Temp(1), RVal::Temp(2), RVal::Unused],
            b: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
            c: unused,
            d: unused,
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: EXT_VMAXS,
        };
        let mins = RawOp {
            kind: K_EXT,
            width: 3,
            dst: 5,
            lanes: 3,
            a: [RVal::Temp(2), RVal::Temp(3), RVal::Temp(4), RVal::Unused],
            b: [RVal::Const(1), RVal::Unused, RVal::Unused, RVal::Unused],
            c: unused,
            d: unused,
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: EXT_VMINS,
        };
        let out_vals = [RVal::Temp(5), RVal::Temp(6), RVal::Temp(7), RVal::Unused];
        let mut raw = vec![maxs, mins];
        fuse_clamp_ops(&mut raw, &out_vals);
        assert_eq!(raw.len(), 1);
        let fused = raw[0];
        assert_eq!(fused.kind(), K_VCLAMPS);
        assert_eq!(fused.width, 3);
        assert_eq!(fused.lanes, 3);
        assert_eq!(fused.dst(), 5);
        assert_eq!(fused.a(), maxs.a());
        assert_eq!(fused.b(), maxs.b());
        assert_eq!(fused.c(), mins.b());
        let keep = RawOp {
            kind: K_ADD,
            width: 1,
            dst: 8,
            lanes: 1,
            a: [RVal::Temp(2), RVal::Unused, RVal::Unused, RVal::Unused],
            b: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
            c: unused,
            d: unused,
            du: RVal::Unused,
            dv: RVal::Unused,
            imm: 0,
        };
        let mut raw = vec![maxs, mins, keep];
        fuse_clamp_ops(&mut raw, &out_vals);
        assert_eq!(raw.len(), 3);
        assert_eq!(raw[0].kind(), K_EXT);
        assert_eq!(raw[0].imm, EXT_VMAXS);
    }

    #[test]
    fn vec_max_min_clamp_fuses_and_matches_the_vm() {
        const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
        const FS_FUSED: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform float uT;
out vec4 fragColor;
void main() {
  vec3 c = texture(uTex, vUv).rgb;
  vec3 a = max(c * uT, 0.0);
  vec3 b = min(a, 1.0);
  fragColor = vec4(b, 1.0);
}
"#;
        const FS_LIVE: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform float uT;
out vec4 fragColor;
void main() {
  vec3 c = texture(uTex, vUv).rgb;
  vec3 a = max(c * uT, 0.0);
  vec3 b = min(a, 1.0);
  fragColor = vec4(b + a * 0.5, 1.0);
}
"#;
        let fused = compile_and_link(VS, FS_FUSED, GlApi::WebGl2, &[]).expect("links");
        let kernel = recognize(&fused, true).expect("fused recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(
            ops.iter().any(|op| op.kind() & 0x9f == K_VCLAMPS),
            "max+min must fuse into clamp"
        );
        assert!(
            !ops.iter()
                .any(|op| op.kind() & 0x9f == K_EXT && matches!(op.c(), EXT_VMAXS | EXT_VMINS)),
            "fused max/min must not remain"
        );
        check_kernel_parity(&fused, &kernel, 64);
        let live = compile_and_link(VS, FS_LIVE, GlApi::WebGl2, &[]).expect("links");
        let kernel = recognize(&live, true).expect("live recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        let ops = &tape.ops[..tape.len as usize];
        assert!(ops
            .iter()
            .any(|op| op.kind() & 0x9f == K_EXT && op.c() == EXT_VMAXS));
        assert!(ops
            .iter()
            .any(|op| op.kind() & 0x9f == K_EXT && op.c() == EXT_VMINS));
        check_kernel_parity(&live, &kernel, 64);
    }
}
