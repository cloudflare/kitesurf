// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::compile::recognize_tape;
use super::{ColorMod, Leaf, NativeFragKernel};
use crate::shader::ir::{CompiledShader, Op, TrivialFragment, VecBinOp};
use crate::shader::CompiledProgram;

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
pub(super) fn is_control(op: &Op) -> bool {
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
