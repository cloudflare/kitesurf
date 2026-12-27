// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{Op, VecBinOp, VecUnOp, MAX_OUTS};

use super::util::{get_q4, mask_from_nonzero, mask_select, set_q4, DstSplit};
use super::{rd, wr, Outs, RegFile};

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

/// True for the heavy `VecUn` ops, which run per live quad and skip dead ones.
#[inline(always)]
fn un_is_heavy(op: VecUnOp) -> bool {
    matches!(
        op,
        VecUnOp::Exp | VecUnOp::Exp2 | VecUnOp::Sin | VecUnOp::Cos
    )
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
pub(super) fn exec_vec_un_math<R: RegFile>(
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

/// One quad of an optional source register: an absent source reads the destination in place.
#[inline(always)]
fn q_or(src: Option<&Lane16>, d: &Lane16, q: usize) -> Lane4 {
    match src {
        Some(v) => v.0[q],
        None => d.0[q],
    }
}

#[inline(never)]
fn vec_mov_one(d: &mut Lane16, src: Option<&Lane16>) {
    if let Some(src) = src {
        *d = *src;
    }
}

#[inline(never)]
fn vec_masked_mov_one(d: &mut Lane16, src: Option<&Lane16>, active: &Lane16) {
    for_quads!(q, {
        d.0[q] = Lane4::select(active.0[q], q_or(src, d, q), d.0[q]);
    });
}

#[inline(never)]
fn vec_bin_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = bin_apply4(op, q_or(a, d, q), q_or(b, d, q));
    });
}

#[inline(never)]
fn vec_bin_s_one(op: VecBinOp, d: &mut Lane16, a: Option<&Lane16>, s: &Lane16) {
    for_quads!(q, {
        d.0[q] = bin_apply4(op, q_or(a, d, q), s.0[q]);
    });
}

#[inline(never)]
fn vec_un_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = un_apply4(op, q_or(src, d, q));
    });
}

#[inline(never)]
fn vec_un_math_one(op: VecUnOp, d: &mut Lane16, src: Option<&Lane16>, active: &Lane16) {
    for_quads!(q, {
        if active.0[q].mask_any() {
            d.0[q] = un_apply4(op, q_or(src, d, q));
        }
    });
}

#[inline(never)]
fn vec_fmadd_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = q_or(a, d, q).mul_add(s.0[q], q_or(c, d, q));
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
        let v = q_or(a, d, q).mul_add(s.0[q], q_or(c, d, q));
        d.0[q] = mask_select4(active.0[q], all_active, v, old);
    });
}

/// `mask_select` over one 2x2 quad.
#[inline(always)]
fn mask_select4(active: Lane4, all_active: bool, value: Lane4, old: Lane4) -> Lane4 {
    if all_active {
        value
    } else {
        Lane4::select(active, value, old)
    }
}

#[inline(never)]
fn vec_fmadd_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, c: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = q_or(a, d, q).mul_add(q_or(b, d, q), q_or(c, d, q));
    });
}

#[inline(never)]
fn vec_fmsub_s_one(d: &mut Lane16, a: Option<&Lane16>, s: &Lane16, c: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = q_or(a, d, q).mul_sub(s.0[q], q_or(c, d, q));
    });
}

#[inline(never)]
fn vec_select_one(d: &mut Lane16, cond: &Lane16, t: Option<&Lane16>, f: Option<&Lane16>) {
    for_quads!(q, {
        d.0[q] = Lane4::select(cond.0[q], q_or(t, d, q), q_or(f, d, q));
    });
}

#[inline(never)]
fn vec_mix_s_one(d: &mut Lane16, a: Option<&Lane16>, b: Option<&Lane16>, t: &Lane16) {
    for_quads!(q, {
        let av = q_or(a, d, q);
        d.0[q] = q_or(b, d, q).sub(av).mul_add(t.0[q], av);
    });
}

#[inline(never)]
fn vec_clamp_s_one(d: &mut Lane16, src: Option<&Lane16>, lo: &Lane16, hi: &Lane16) {
    for_quads!(q, {
        d.0[q] = q_or(src, d, q).max(lo.0[q]).min(hi.0[q]);
    });
}

/// Splits `regs` into the destination window of `count` registers and the read-only windows
/// around it, then runs `f` for every destination register with its optional source registers.
/// A source that starts at `dst` is `None`, so the kernel reads the destination register in
/// place; a window that straddles the destination rejects the split and keeps the checked path.
#[inline(always)]
fn vec_map<'a, const N: usize>(
    split: DstSplit<'a>,
    srcs: [u16; N],
    mut f: impl FnMut(&mut Lane16, [Option<&Lane16>; N]),
) -> Option<()> {
    let len = split.dst.len();
    let dst_i = split.dst_start;
    let mut iters: [Option<core::slice::Iter<'a, Lane16>>; N] = [const { None }; N];
    for (slot, reg) in iters.iter_mut().zip(srcs) {
        if usize::from(reg) != dst_i {
            *slot = Some(split.pick(usize::from(reg), len)?.iter());
        }
    }
    for d in split.dst.iter_mut() {
        let mut vals: [Option<&'a Lane16>; N] = [None; N];
        for (v, it) in vals.iter_mut().zip(iters.iter_mut()) {
            *v = it.as_mut().and_then(|it| it.next());
        }
        f(d, vals);
    }
    Some(())
}

/// Splits the destination window and runs `f` over it, returning `false` when a register window
/// does not fit and the caller keeps the checked path.
#[inline(always)]
fn vec_fast<const N: usize>(
    regs: &mut [Lane16],
    dst: u16,
    srcs: [u16; N],
    count: u8,
    f: impl FnMut(&mut Lane16, [Option<&Lane16>; N]),
) -> bool {
    DstSplit::new(regs, dst, usize::from(count))
        .is_some_and(|split| vec_map(split, srcs, f).is_some())
}

/// `vec_fast` for a kernel with `M` scalar register operands: each scalar is picked from the
/// same split, so a scalar inside the destination window keeps the checked path.
#[inline(always)]
fn vec_fast_s<const N: usize, const M: usize>(
    regs: &mut [Lane16],
    dst: u16,
    srcs: [u16; N],
    scalars: [u16; M],
    count: u8,
    mut f: impl FnMut(&mut Lane16, [Option<&Lane16>; N], [&Lane16; M]),
) -> bool {
    let zero = Lane16::zero();
    let Some(split) = DstSplit::new(regs, dst, usize::from(count)) else {
        return false;
    };
    let mut srefs: [&Lane16; M] = [&zero; M];
    for (slot, reg) in srefs.iter_mut().zip(scalars) {
        let Some(found) = split.pick(usize::from(reg), 1).and_then(|w| w.first()) else {
            return false;
        };
        *slot = found;
    }
    vec_map(split, srcs, |d, w| f(d, w, srefs)).is_some()
}

/// The register operands of an elementwise vector op, in the order every kernel reads them:
/// `(dst, a, b, c, count)`. Ops outside the family report `count == 0`.
#[inline(always)]
#[rustfmt::skip]
fn op_operands(op: Op) -> (u16, u16, u16, u16, u8) {
    match op {
        Op::VecMov { count, dst, src } => (dst, src, src, src, count),
        Op::VecMaskedMov { count, dst, src } => (dst, src, src, src, count),
        Op::VecBin { count, dst, a, b, .. } => (dst, a, b, b, count),
        Op::VecBinS { count, dst, a, s, .. } => (dst, a, s, s, count),
        Op::VecUn { count, dst, src, .. } => (dst, src, src, src, count),
        Op::VecFmaddS { count, dst, a, s, c } => (dst, a, s, c, count),
        Op::VecMaskedFmaddS { count, dst, a, s, c } => (dst, a, s, c, count),
        Op::VecFmadd { count, dst, a, b, c } => (dst, a, b, c, count),
        Op::VecFmsubS { count, dst, a, s, c } => (dst, a, s, c, count),
        Op::VecSelect { count, dst, cond, t, f } => (dst, cond, t, f, count),
        Op::VecMixS { count, dst, a, b, t } => (dst, a, b, t, count),
        Op::VecClampS { count, dst, src, lo, hi } => (dst, src, lo, hi, count),
        _ => (0, 0, 0, 0, 0),
    }
}

/// Runs one elementwise vector op. One shared body keeps both interpreters from carrying their
/// own copy, and its two call sites keep `wasm-opt -O3` from folding it into `fast_op::run`.
#[inline(never)]
pub(super) fn exec_vec_op(regs: &mut [Lane16], op: Op, active: &Lane16, all_active: bool) {
    let (dst, a, b, c, count) = op_operands(op);
    let ok = match op {
        Op::VecMov { .. } => vec_fast(regs, dst, [a], count, |d, w| vec_mov_one(d, w[0])),
        Op::VecMaskedMov { .. } => vec_fast(regs, dst, [a], count, |d, w| {
            vec_masked_mov_one(d, w[0], active)
        }),
        Op::VecBin { op: bop, .. } => vec_fast(regs, dst, [a, b], count, |d, w| {
            vec_bin_one(bop, d, w[0], w[1])
        }),
        Op::VecBinS { op: bop, .. } => vec_fast_s(regs, dst, [a], [b], count, |d, w, s| {
            vec_bin_s_one(bop, d, w[0], s[0])
        }),
        Op::VecUn { op: uop, .. } => {
            if un_is_heavy(uop) {
                vec_fast(regs, dst, [a], count, |d, w| {
                    vec_un_math_one(uop, d, w[0], active)
                })
            } else {
                vec_fast(regs, dst, [a], count, |d, w| vec_un_one(uop, d, w[0]))
            }
        }
        Op::VecFmaddS { .. } => vec_fast_s(regs, dst, [a, c], [b], count, |d, w, s| {
            vec_fmadd_s_one(d, w[0], s[0], w[1])
        }),
        Op::VecMaskedFmaddS { .. } => vec_fast_s(regs, dst, [a, c], [b], count, |d, w, s| {
            vec_masked_fmadd_s_one(d, w[0], s[0], w[1], active, all_active)
        }),
        Op::VecFmadd { .. } => vec_fast(regs, dst, [a, b, c], count, |d, w| {
            vec_fmadd_one(d, w[0], w[1], w[2])
        }),
        Op::VecFmsubS { .. } => vec_fast_s(regs, dst, [a, c], [b], count, |d, w, s| {
            vec_fmsub_s_one(d, w[0], s[0], w[1])
        }),
        Op::VecSelect { .. } => vec_fast_s(regs, dst, [b, c], [a], count, |d, w, s| {
            vec_select_one(d, &mask_from_nonzero(*s[0]), w[0], w[1])
        }),
        Op::VecMixS { .. } => vec_fast_s(regs, dst, [a, b], [c], count, |d, w, s| {
            vec_mix_s_one(d, w[0], w[1], s[0])
        }),
        Op::VecClampS { .. } => vec_fast_s(regs, dst, [a], [b, c], count, |d, w, s| {
            vec_clamp_s_one(d, w[0], s[0], s[1])
        }),
        _ => return,
    };
    if !ok {
        vec_op_checked(regs, op, dst, a, b, c, count, active);
    }
}

/// Cold fallback for every elementwise vector op whose register window does not split cleanly
/// around the destination: one quad at a time through the saturating accessors. `a`, `b` and `c`
/// are the op's register operands in the order `op_operands` returns them.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn vec_op_checked(
    regs: &mut [Lane16],
    op: Op,
    dst: u16,
    a: u16,
    b: u16,
    c: u16,
    count: u8,
    active: &Lane16,
) {
    // Scalar operands are read once before the loop, as the split fast path does, so a
    // scalar register inside the destination window keeps its value from before the op.
    let snap = |r: u16| regs.get(usize::from(r)).copied();
    let (sa, sb, sc) = (snap(a), snap(b), snap(c));
    let cond = mask_from_nonzero(sa.unwrap_or_else(Lane16::zero));
    let fixed =
        |v: Option<Lane16>, q: u8| -> Lane4 { v.map_or_else(Lane4::zero, |x| x.0[usize::from(q)]) };
    for k in 0..u16::from(count) {
        let (d, va, vb, vc) = (
            dst.wrapping_add(k),
            a.wrapping_add(k),
            b.wrapping_add(k),
            c.wrapping_add(k),
        );
        for_quads!(q, {
            let q = q as u8;
            let old = get_q4(regs, d, q);
            let out = match op {
                Op::VecMov { .. } => get_q4(regs, va, q),
                Op::VecMaskedMov { .. } => {
                    let v = get_q4(regs, va, q);
                    Lane4::select(active.0[usize::from(q)], v, old)
                }
                Op::VecBin { op: bop, .. } => {
                    bin_apply4(bop, get_q4(regs, va, q), get_q4(regs, vb, q))
                }
                Op::VecBinS { op: bop, .. } => bin_apply4(bop, get_q4(regs, va, q), fixed(sb, q)),
                Op::VecUn { op: uop, .. } => {
                    // A heavy `VecUn` skips dead quads, so they keep their old lanes.
                    if un_is_heavy(uop) && !active.0[usize::from(q)].mask_any() {
                        old
                    } else {
                        un_apply4(uop, get_q4(regs, va, q))
                    }
                }
                Op::VecFmaddS { .. } => {
                    get_q4(regs, va, q).mul_add(fixed(sb, q), get_q4(regs, vc, q))
                }
                Op::VecFmadd { .. } => {
                    get_q4(regs, va, q).mul_add(get_q4(regs, vb, q), get_q4(regs, vc, q))
                }
                Op::VecMaskedFmaddS { .. } => {
                    let v = get_q4(regs, va, q).mul_add(fixed(sb, q), get_q4(regs, vc, q));
                    Lane4::select(active.0[usize::from(q)], v, old)
                }
                Op::VecFmsubS { .. } => {
                    get_q4(regs, va, q).mul_sub(fixed(sb, q), get_q4(regs, vc, q))
                }
                Op::VecSelect { .. } => Lane4::select(
                    cond.0[usize::from(q)],
                    get_q4(regs, vb, q),
                    get_q4(regs, vc, q),
                ),
                Op::VecMixS { .. } => {
                    let av = get_q4(regs, va, q);
                    get_q4(regs, vb, q).sub(av).mul_add(fixed(sc, q), av)
                }
                _ => get_q4(regs, va, q).max(fixed(sb, q)).min(fixed(sc, q)),
            };
            set_q4(regs, d, q, out);
        });
    }
}

#[inline(always)]
pub(super) fn vec_load_input(
    regs: &mut [Lane16],
    inputs: &[Lane16],
    dst: u16,
    slot: u16,
    count: u8,
) -> bool {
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
        vec_mov_one(d, Some(v));
    }
    true
}

#[cold]
#[inline(never)]
pub(super) fn vec_load_input_checked(
    regs: &mut [Lane16],
    inputs: &[Lane16],
    dst: u16,
    slot: u16,
    count: u8,
) {
    for k in 0..u16::from(count) {
        let v = inputs
            .get(usize::from(slot) + usize::from(k))
            .copied()
            .unwrap_or_else(Lane16::zero);
        wr(regs, dst.wrapping_add(k), v);
    }
}

#[inline(never)]
fn store_output_one(out: &mut Lane16, value: &Lane16, active: &Lane16, all_active: bool) {
    for_quads!(q, {
        out.0[q] = mask_select4(active.0[q], all_active, value.0[q], out.0[q]);
    });
}

/// Writes one `StoreOutput` register: fragment outputs merge by the live lanes, vertex outputs
/// copy straight into the stage's window.
#[inline(always)]
pub(super) fn store_output_slot(
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    slot: usize,
    value: Lane16,
) {
    if fragment {
        if slot < MAX_OUTS * 4 {
            if let Some(out) = outs.frag.as_mut().and_then(|o| o.get_mut(slot / 4)) {
                out[slot % 4] = mask_select(active, all_active, value, out[slot % 4]);
            }
        }
    } else if let Some(v_out) = outs.vert.as_mut() {
        if let Some(out) = v_out.get_mut(slot) {
            *out = value;
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn vec_store_output(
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
            vec_mov_one(out, Some(value));
        }
        true
    }
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn vec_store_output_checked(
    regs: &mut [Lane16],
    outs: &mut Outs<'_>,
    active: &Lane16,
    all_active: bool,
    fragment: bool,
    src: u16,
    slot: u16,
    count: u8,
) {
    for k in 0..u16::from(count) {
        let value = rd(regs, src.wrapping_add(k));
        let slot = usize::from(slot) + usize::from(k);
        store_output_slot(outs, active, all_active, fragment, slot, value);
    }
}
