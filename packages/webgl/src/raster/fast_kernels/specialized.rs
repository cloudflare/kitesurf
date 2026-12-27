// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{ColorMod, Fast2DTable, Leaf, NativeFragKernel};
use crate::math::{Lane4, Lane16};
use crate::shader::ir::TextureSampler;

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
pub(super) fn eval_normal_mapped_tex2d(
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    fast_2d: &Fast2DTable<'_>,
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
            fast_2d,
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
    if let Some(unit) = fast_2d.get(*sampler) {
        unit.sample_into(&u_row[0], &v_row[0], active, out);
    } else {
        samplers.sample_2d_16(*sampler, &u_row[0], &v_row[0], active, out);
    }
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
    fast_2d: &Fast2DTable<'_>,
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
    if let Some(unit) = fast_2d.get(sampler) {
        unit.sample_into(&uv[0], &uv[1], active, out);
    } else {
        samplers.sample_2d_16(sampler, &uv[0], &uv[1], active, out);
    }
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
pub(super) fn apply_color_mod_in_place(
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
