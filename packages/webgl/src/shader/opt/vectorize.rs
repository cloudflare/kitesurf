// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scalar-to-vector coalescing, fmsub/fmadd fusion, clustering, and dot3 fusions.

use super::*;

/// Coalesces a run of `n` (2..=4) consecutive identical scalar ops over contiguous registers
/// into one `Vec*` op. Lanes execute in ascending order, so a source range aliasing an earlier
/// lane's destination is refused.
pub(super) fn try_vectorize(run: &[Op]) -> Option<Op> {
    let n = run.len() as u16;
    let count = run.len() as u8;
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0 + n <= d0;
    let is_seq = |get: &dyn Fn(Op) -> Option<u16>| -> Option<u16> {
        let base = get(run[0])?;
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(op)? != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let is_same = |get: &dyn Fn(Op) -> Option<u16>| -> Option<u16> {
        let base = get(run[0])?;
        if run[1..].iter().all(|&op| get(op) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };

    match run[0] {
        Op::Mov { .. } => {
            let dst = is_seq(&|op| match op {
                Op::Mov { dst, .. } => Some(dst),
                _ => None,
            })?;
            let src = is_seq(&|op| match op {
                Op::Mov { src, .. } => Some(src),
                _ => None,
            })?;
            range_ok(dst, src).then_some(Op::VecMov { count, dst, src })
        }
        Op::MaskedMov { .. } => {
            let dst = is_seq(&|op| match op {
                Op::MaskedMov { dst, .. } => Some(dst),
                _ => None,
            })?;
            let src = is_seq(&|op| match op {
                Op::MaskedMov { src, .. } => Some(src),
                _ => None,
            })?;
            range_ok(dst, src).then_some(Op::VecMaskedMov { count, dst, src })
        }
        Op::Select { .. } => {
            let cond = is_same(&|op| match op {
                Op::Select { cond, .. } => Some(cond),
                _ => None,
            })?;
            let dst = is_seq(&|op| match op {
                Op::Select { dst, .. } => Some(dst),
                _ => None,
            })?;
            let t = is_seq(&|op| match op {
                Op::Select { t, .. } => Some(t),
                _ => None,
            })?;
            let f = is_seq(&|op| match op {
                Op::Select { f, .. } => Some(f),
                _ => None,
            })?;
            // One `VecSelect` reads the condition once, so a condition lane the run overwrites
            // would otherwise have been re-read after its own write.
            if u32::from(cond) >= u32::from(dst) && u32::from(cond) < u32::from(dst) + u32::from(n)
            {
                return None;
            }
            (range_ok(dst, t) && range_ok(dst, f)).then_some(Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f,
            })
        }
        Op::MulAdd { .. } => {
            vectorize_fmadd(run, count, n, false).or_else(|| vectorize_fmadd_vec(run, count, n))
        }
        Op::MaskedMulAdd { .. } => vectorize_fmadd(run, count, n, true),
        _ => {
            if let Some((kind, _, _, _)) = bin_parts(run[0]) {
                let dst = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.1))?;
                let a_seq = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2));
                let b_seq = is_seq(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3));
                let a_same = is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2));
                let b_same = is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3));
                // `step(edge, x)` is not commutative: the edge operand always stays first.
                if kind == VecBinOp::Step {
                    if let (Some(edge), Some(x)) = (a_seq, b_seq) {
                        if range_ok(dst, edge) && range_ok(dst, x) {
                            return Some(Op::VecBin {
                                op: kind,
                                count,
                                dst,
                                a: edge,
                                b: x,
                            });
                        }
                    }
                    if let (Some(edge), Some(x)) = (a_seq, b_same) {
                        if range_ok(dst, edge) && scalar_ok(dst, x) {
                            return Some(Op::VecBinS {
                                op: kind,
                                count,
                                dst,
                                a: edge,
                                s: x,
                            });
                        }
                    }
                    if let (Some(x), Some(edge)) = (b_seq, a_same) {
                        if range_ok(dst, x) && scalar_ok(dst, edge) {
                            return Some(Op::VecBinS {
                                op: VecBinOp::StepR,
                                count,
                                dst,
                                a: x,
                                s: edge,
                            });
                        }
                    }
                    return None;
                }
                if let (Some(a), Some(b)) = (a_seq, b_seq) {
                    if range_ok(dst, a) && range_ok(dst, b) {
                        return Some(Op::VecBin {
                            op: kind,
                            count,
                            dst,
                            a,
                            b,
                        });
                    }
                }
                if let (Some(a), Some(s)) = (
                    a_seq,
                    is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.3)),
                ) {
                    if range_ok(dst, a) && scalar_ok(dst, s) {
                        return Some(Op::VecBinS {
                            op: kind,
                            count,
                            dst,
                            a,
                            s,
                        });
                    }
                }
                let commutative = matches!(
                    kind,
                    VecBinOp::Add | VecBinOp::Mul | VecBinOp::Min | VecBinOp::Max
                );
                if commutative {
                    if let (Some(a), Some(s)) = (
                        b_seq,
                        is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2)),
                    ) {
                        if range_ok(dst, a) && scalar_ok(dst, s) {
                            return Some(Op::VecBinS {
                                op: kind,
                                count,
                                dst,
                                a,
                                s,
                            });
                        }
                    }
                }
                // Non-commutative `Sub`/`Div` with the shared scalar on the left still pack:
                // `s - x` is `VecBinS::SubR { a: x, s }` and `s / x` is `DivR`.
                let reversed = match kind {
                    VecBinOp::Sub => Some(VecBinOp::SubR),
                    VecBinOp::Div => Some(VecBinOp::DivR),
                    _ => None,
                };
                if let (Some(op), Some(x), Some(s)) = (
                    reversed,
                    b_seq,
                    is_same(&|op| bin_parts(op).filter(|p| p.0 == kind).map(|p| p.2)),
                ) {
                    if range_ok(dst, x) && scalar_ok(dst, s) {
                        return Some(Op::VecBinS {
                            op,
                            count,
                            dst,
                            a: x,
                            s,
                        });
                    }
                }
                return None;
            }
            if let Some((kind, _, _)) = un_parts(run[0]) {
                let dst = is_seq(&|op| un_parts(op).filter(|p| p.0 == kind).map(|p| p.1))?;
                let src = is_seq(&|op| un_parts(op).filter(|p| p.0 == kind).map(|p| p.2))?;
                return range_ok(dst, src).then_some(Op::VecUn {
                    op: kind,
                    count,
                    dst,
                    src,
                });
            }
            None
        }
    }
}

/// Coalesces a `MulAdd`/`MaskedMulAdd` run into `VecFmaddS`/`VecMaskedFmaddS` when one factor is
/// a contiguous range and the other is one shared scalar.
pub(super) fn vectorize_fmadd(run: &[Op], count: u8, n: u16, masked: bool) -> Option<Op> {
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0 + n <= d0;
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } if !masked => Some((dst, a, b, c)),
            Op::MaskedMulAdd { dst, a, b, c } if masked => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let same = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        if run[1..].iter().all(|&op| parts(op).map(get) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };
    let dst = seq(&|p| p.0)?;
    let c = seq(&|p| p.3)?;
    if !range_ok(dst, c) {
        return None;
    }
    let (a, s) = match (seq(&|p| p.1), same(&|p| p.2)) {
        (Some(a), Some(s)) => (a, s),
        _ => (seq(&|p| p.2)?, same(&|p| p.1)?),
    };
    if !range_ok(dst, a) || !scalar_ok(dst, s) {
        return None;
    }
    Some(if masked {
        Op::VecMaskedFmaddS {
            count,
            dst,
            a,
            s,
            c,
        }
    } else {
        Op::VecFmaddS {
            count,
            dst,
            a,
            s,
            c,
        }
    })
}

/// Coalesces a `MulAdd` run whose two factors are both contiguous ranges into `VecFmadd`.
pub(super) fn vectorize_fmadd_vec(run: &[Op], count: u8, n: u16) -> Option<Op> {
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let dst = seq(&|p| p.0)?;
    let a = seq(&|p| p.1)?;
    let b = seq(&|p| p.2)?;
    let c = seq(&|p| p.3)?;
    if !range_ok(dst, a) || !range_ok(dst, b) || !range_ok(dst, c) {
        return None;
    }
    Some(Op::VecFmadd {
        count,
        dst,
        a,
        b,
        c,
    })
}

/// Coalesces a `MulAdd` run `dst_k = a_k * s + c` with one shared factor and one shared addend
/// into `VecBinS{Mul}` + `VecBinS{Add}`: the VM's `VecFmaddS` reads a contiguous addend range,
/// not a splat, so a shared `c` needs the two-op form. Both ops write `dst`, so no register grows.
pub(super) fn vectorize_shared_mul_add(run: &[Op], count: u8, n: u16) -> Option<[Op; 2]> {
    let scalar_ok = |d0: u16, s: u16| s < d0 || s >= d0 + n - 1;
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    let parts = |op: Op| -> Option<(u16, u16, u16, u16)> {
        match op {
            Op::MulAdd { dst, a, b, c } => Some((dst, a, b, c)),
            _ => None,
        }
    };
    let seq = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        for (i, &op) in run.iter().enumerate().skip(1) {
            if get(parts(op)?) != base.checked_add(i as u16)? {
                return None;
            }
        }
        Some(base)
    };
    let same = |get: &dyn Fn((u16, u16, u16, u16)) -> u16| -> Option<u16> {
        let base = get(parts(run[0])?);
        if run[1..].iter().all(|&op| parts(op).map(get) == Some(base)) {
            Some(base)
        } else {
            None
        }
    };
    let dst = seq(&|p| p.0)?;
    let c = same(&|p| p.3)?;
    if !scalar_ok(dst, c) {
        return None;
    }
    if let (Some(a), Some(b)) = (seq(&|p| p.1), seq(&|p| p.2)) {
        if count < 3 || !range_ok(dst, a) || !range_ok(dst, b) {
            return None;
        }
        return Some([
            Op::VecBin {
                op: VecBinOp::Mul,
                count,
                dst,
                a,
                b,
            },
            Op::VecBinS {
                op: VecBinOp::Add,
                count,
                dst,
                a: dst,
                s: c,
            },
        ]);
    }
    let (a, s) = match (seq(&|p| p.1), same(&|p| p.2)) {
        (Some(a), Some(s)) => (a, s),
        _ => (seq(&|p| p.2)?, same(&|p| p.1)?),
    };
    if !range_ok(dst, a) || !scalar_ok(dst, s) {
        return None;
    }
    Some([
        Op::VecBinS {
            op: VecBinOp::Mul,
            count,
            dst,
            a,
            s,
        },
        Op::VecBinS {
            op: VecBinOp::Add,
            count,
            dst,
            a: dst,
            s: c,
        },
    ])
}

pub(super) fn ranges_overlap(a: u16, b: u16, n: u16) -> bool {
    let (a, b, n) = (u32::from(a), u32::from(b), u32::from(n));
    a < b + n && b < a + n
}

/// True when no op after `from` in its straight-line block reads a lane of `base..base + count`
/// before that lane is written again, so the value left in the range is never observed. A read
/// the scan cannot rule out inside the block, or a range still unresolved `MAX_LOCAL_SCAN` ops
/// later, is a no.
pub(super) fn value_dead_after(
    ops: &[Op],
    blocks: &[u32],
    base: u16,
    count: u16,
    from: usize,
) -> bool {
    let Some(&block) = blocks.get(from) else {
        return false;
    };
    let end = u32::from(base) + u32::from(count);
    let full = if count >= 32 {
        u32::MAX
    } else {
        (1u32 << count) - 1
    };
    let stop = (from + 1 + MAX_LOCAL_SCAN).min(ops.len());
    let mut dead = 0u32;
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for (k, op) in ops.iter().enumerate().take(stop).skip(from + 1) {
        if blocks[k] != block {
            return false;
        }
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            if u32::from(r) >= u32::from(base)
                && u32::from(r) < end
                && dead & (1 << (r - base)) == 0
            {
                return false;
            }
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if u32::from(r) >= u32::from(base) && u32::from(r) < end {
                dead |= 1 << (r - base);
            }
        }
        if dead & full == full {
            return true;
        }
    }
    stop == ops.len()
}

/// Fuses `tmp = a * s` followed by `dst = tmp - c` into `VecFmsubS`, which computes exactly
/// `a * s - c`.
pub(super) fn try_fuse_fmsub(first: Op, second: Op) -> Option<Op> {
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        a,
        s,
    } = first
    else {
        return None;
    };
    let Op::VecBin {
        op: VecBinOp::Sub,
        count: count2,
        dst,
        a: tmp2,
        b: c,
    } = second
    else {
        return None;
    };
    let n = u16::from(count);
    if count != count2 || tmp != tmp2 || ranges_overlap(c, tmp, n) {
        return None;
    }
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    if !range_ok(dst, a) || !range_ok(dst, c) {
        return None;
    }
    Some(Op::VecFmsubS {
        count,
        dst,
        a,
        s,
        c,
    })
}

/// Fuses `tmp = a * s` followed by `dst = x - tmp`. `VecFmsubS` computes `a * s - c`, so the
/// reversed subtract needs `VecFmaddS` over `-s`: `a * -s + x`. Negation is exact and IEEE
/// subtraction is addition of the negated operand, so that is bit-identical to `x - a * s`.
pub(super) fn try_fuse_fmadd_rev(first: Op, second: Op) -> Option<Op> {
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        a,
        s,
    } = first
    else {
        return None;
    };
    let Op::VecBin {
        op: VecBinOp::Sub,
        count: count2,
        dst,
        a: x,
        b: tmp2,
    } = second
    else {
        return None;
    };
    let n = u16::from(count);
    if count != count2 || tmp != tmp2 {
        return None;
    }
    let range_ok = |d0: u16, s0: u16| s0 >= d0 || s0.checked_add(n).is_some_and(|end| end <= d0);
    if !range_ok(dst, a) || !range_ok(dst, x) {
        return None;
    }
    Some(Op::VecFmaddS {
        count,
        dst,
        a,
        s,
        c: x,
    })
}

/// One `VecBinS` multiply and the later subtract it fuses into, with the operand order that
/// decides whether the fused op needs the negated scalar.
pub(super) struct FmsubSite {
    pub(super) at: usize,
    pub(super) partner: usize,
    pub(super) count: u8,
    pub(super) dst: u16,
    pub(super) a: u16,
    pub(super) s: u16,
    /// The subtrahend of `VecFmsubS` (`c`), or the minuend of `VecFmaddS` (`x`).
    pub(super) other: u16,
    /// Set for the reversed `x - a * s` form, which is `VecFmaddS` over `-s`.
    pub(super) reversed: bool,
}

impl FmsubSite {
    pub(super) fn fused(&self, s: u16) -> Op {
        let (count, dst, a, c) = (self.count, self.dst, self.a, self.other);
        if self.reversed {
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            }
        } else {
            Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
            }
        }
    }
}

/// The later subtract that a `VecBinS` multiply at `i` can fuse with, when both sit in one
/// straight-line block, nothing between them touches the product or the multiply inputs, and the
/// product is dead after the subtract.
pub(super) fn fmsub_partner(
    ops: &[Op],
    blocks: &[u32],
    reads: &[u32],
    i: usize,
) -> Option<FmsubSite> {
    let first = *ops.get(i)?;
    let Op::VecBinS {
        op: VecBinOp::Mul,
        count,
        dst: tmp,
        ..
    } = first
    else {
        return None;
    };
    let n = u16::from(count);
    let block = blocks.get(i).copied()?;
    let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
    for j in i + 1..stop {
        if blocks.get(j).copied() != Some(block) {
            break;
        }
        let Op::VecBin {
            op: VecBinOp::Sub,
            count: count2,
            a: lhs,
            b: rhs,
            ..
        } = ops[j]
        else {
            continue;
        };
        if count != count2 {
            continue;
        }
        let fused = if lhs == tmp {
            // `dst = tmp - rhs`
            try_fuse_fmsub(first, ops[j])
        } else if rhs == tmp {
            // `dst = lhs - tmp`
            try_fuse_fmadd_rev(first, ops[j])
        } else {
            None
        };
        let Some(fused) = fused else { continue };
        let (count, dst, a, s, other, reversed) = match fused {
            Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
            } => (count, dst, a, s, c, false),
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            } => (count, dst, a, s, c, true),
            _ => continue,
        };
        // The fused op reads `a` and `s` at the subtract, so neither may change in between; the
        // other subtract operand is read at the same index in both forms.
        let clobbered = (i + 1..j).any(|k| {
            op_writes_range(&ops[k], a, n)
                || op_writes_reg(&ops[k], s)
                || op_reads_range(&ops[k], tmp, n)
                || op_writes_range(&ops[k], tmp, n)
        });
        if clobbered {
            continue;
        }
        // A whole-program read count of one per lane proves the product dead everywhere; the
        // block scan catches temps whose registers are reused later in a long straight line.
        let unread = (0..n).all(|k| reads.get((tmp + k) as usize).copied().unwrap_or(0) == 1);
        if dst != tmp && !unread && !value_dead_after(ops, blocks, tmp, n, j) {
            continue;
        }
        return Some(FmsubSite {
            at: i,
            partner: j,
            count,
            dst,
            a,
            s,
            other,
            reversed,
        });
    }
    None
}

/// A register holding `-value(s)` for a draw-invariant scalar, created once per compile. A
/// constant becomes a second `const_inits` entry; a uniform is negated once in `setup_ops`.
pub(super) fn negate_scalar(shader: &mut CompiledShader, s: u16) -> Option<u16> {
    if let Some(&(_, v)) = shader.const_inits.iter().find(|&&(r, _)| r == s) {
        let value = -v;
        if let Some(&(r, _)) = shader
            .const_inits
            .iter()
            .find(|&&(_, w)| w.to_bits() == value.to_bits())
        {
            return Some(r);
        }
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.const_inits.push((r, value));
        return Some(r);
    }
    if shader.uniform_inits.iter().any(|&(r, _)| r == s) {
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.setup_ops.push(Op::Neg { dst: r, src: s });
        return Some(r);
    }
    // A draw-level setup output is invariant when the body never rewrites it.
    if shader.setup_ops.iter().any(|op| op.writes_reg(s))
        && !shader.ops.iter().any(|op| op.writes_reg(s))
    {
        if let Some(&Op::Neg { dst, .. }) = shader
            .setup_ops
            .iter()
            .find(|op| matches!(op, Op::Neg { src, .. } if *src == s))
        {
            return Some(dst);
        }
        let r = alloc_fresh(&mut shader.num_regs, 1)?;
        shader.setup_ops.push(Op::Neg { dst: r, src: s });
        return Some(r);
    }
    None
}

/// Fuses `VecBinS` multiplies with a later subtract and the other multiply-add lowerings.
#[inline(never)]
pub(super) fn fuse_vec_fmsub(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let mut scaled = false;
    let mut subtracted = false;
    let mut scalar_sub = false;
    let mut prev_mul = false;
    for op in &shader.ops {
        match op {
            Op::VecBinS {
                op: VecBinOp::Mul, ..
            } => {
                scaled = true;
                prev_mul = false;
            }
            Op::VecBin {
                op: VecBinOp::Sub, ..
            } => {
                subtracted = true;
                prev_mul = false;
            }
            Op::Mul { .. } => prev_mul = true,
            Op::Sub { .. } => {
                scalar_sub |= prev_mul;
                prev_mul = false;
            }
            _ => prev_mul = false,
        }
    }
    if scaled && subtracted {
        fuse_vec_fmsub_sites(shader);
    }
    if scalar_sub {
        fuse_scalar_fmsub_sites(shader);
    }
    if shader.ops.iter().any(|op| matches!(op, Op::Neg { .. })) {
        fuse_neg_uses(shader);
    }
}

/// Fuses a `VecBinS` multiply with a later subtract in the same block, dropping the multiply and
/// writing the result where the subtract was.
#[inline(never)]
pub(super) fn fuse_vec_fmsub_sites(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let mut scaled = false;
    let mut subtracted = false;
    for op in &shader.ops {
        match op {
            Op::VecBinS {
                op: VecBinOp::Mul, ..
            } => scaled = true,
            Op::VecBin {
                op: VecBinOp::Sub, ..
            } => subtracted = true,
            _ => {}
        }
        if scaled && subtracted {
            break;
        }
    }
    if !scaled || !subtracted {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let reads = count_reads(&shader.ops, shader.num_regs);
    let mut sites: Vec<FmsubSite> = Vec::new();
    let mut i = 0;
    while i < shader.ops.len() {
        match fmsub_partner(&shader.ops, &blocks, &reads, i) {
            Some(site) => {
                i = site.partner + 1;
                sites.push(site);
            }
            None => i += 1,
        }
    }
    if sites.is_empty() {
        return;
    }
    // A reversed site needs `-s`; build one per distinct scalar and drop the sites whose scalar
    // is not a draw invariant.
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut keep = vec![true; sites.len()];
    for (k, site) in sites.iter().enumerate() {
        if !site.reversed {
            continue;
        }
        if negated.iter().any(|&(from, _)| from == site.s) {
            continue;
        }
        match negate_scalar(shader, site.s) {
            Some(to) => negated.push((site.s, to)),
            None => keep[k] = false,
        }
    }
    let negated_of = |s: u16| {
        negated
            .iter()
            .find(|&&(from, _)| from == s)
            .map(|&(_, to)| to)
    };
    let mut out = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut next = 0usize;
    let mut i = 0;
    while i < shader.ops.len() {
        remap[i] = out.len() as u32;
        if let Some(site) = sites.get(next).filter(|site| site.at == i && keep[next]) {
            let j = site.partner;
            let base = out.len() as u32;
            for (offset, slot) in remap[i + 1..=j].iter_mut().enumerate() {
                *slot = base + offset as u32;
            }
            out.extend_from_slice(&shader.ops[i + 1..j]);
            let s = negated_of(site.s).unwrap_or(site.s);
            out.push(site.fused(s));
            next += 1;
            i = j + 1;
            continue;
        }
        if sites.get(next).is_some_and(|site| site.at == i) {
            next += 1;
        }
        out.push(shader.ops[i]);
        i += 1;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
}

#[derive(Clone, Copy)]
pub(super) enum NegUseKind {
    Add,
    Sub,
    Mul,
    Div,
}

pub(super) struct NegUse {
    pub(super) at: usize,
    pub(super) dst: u16,
    pub(super) kind: NegUseKind,
    pub(super) other: u16,
}

pub(super) struct NegPlan {
    pub(super) neg_at: usize,
    pub(super) src: u16,
    pub(super) uses: Vec<NegUse>,
}

/// Folds a scalar `Neg` into every local use that can absorb it: `x + (-s)` becomes `x - s`,
/// `x - (-s)` becomes `x + s`, `(-s) * c` becomes `s * (-c)` and `c / (-s)` becomes `(-c) / s`.
#[inline(never)]
#[optimize(size)]
pub(super) fn fuse_neg_uses(shader: &mut CompiledShader) {
    let has_adjacent_use = shader.ops.windows(2).any(|w| match (w[0], w[1]) {
        (
            Op::Neg { dst, .. },
            Op::Add { a, b, .. }
            | Op::Sub { a, b, .. }
            | Op::Mul { a, b, .. }
            | Op::Div { a, b, .. },
        ) => a == dst || b == dst,
        _ => false,
    });
    if !has_adjacent_use {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let targets = collect_jump_targets(&shader.ops);
    let mut plans: Vec<NegPlan> = Vec::new();
    let mut claimed = vec![false; shader.ops.len()];
    let mut reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        let Op::Neg { dst: t, src: s } = *op else {
            continue;
        };
        if t == s || targets[i] {
            continue;
        }
        let block = blocks[i];
        let mut uses: Vec<NegUse> = Vec::new();
        let mut ok = true;
        let mut src_written = false;
        let mut last_use = i;
        for (k, op) in shader.ops.iter().enumerate().skip(i + 1) {
            if blocks[k] != block {
                break;
            }
            if targets[k] {
                ok = false;
                break;
            }
            reads.clear();
            op.collect_reads(&mut reads);
            let reads_t = reads.iter().filter(|&&r| r == t).count();
            if reads_t > 0 {
                if src_written || claimed[k] {
                    ok = false;
                    break;
                }
                let replacement = match *op {
                    Op::Add { dst, a, b } if a == t && b != t => Some((dst, NegUseKind::Add, b)),
                    Op::Add { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Add, a)),
                    Op::Sub { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Sub, a)),
                    Op::Mul { dst, a, b } if a == t && b != t => Some((dst, NegUseKind::Mul, b)),
                    Op::Mul { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Mul, a)),
                    Op::Div { dst, a, b } if b == t && a != t => Some((dst, NegUseKind::Div, a)),
                    _ => None,
                };
                let Some((dst, kind, other)) = replacement else {
                    ok = false;
                    break;
                };
                if reads_t != 1 {
                    ok = false;
                    break;
                }
                uses.push(NegUse {
                    at: k,
                    dst,
                    kind,
                    other,
                });
                last_use = k;
            }
            if op.writes_reg(s) {
                src_written = true;
            }
            if op.writes_reg(t) || op.is_control() {
                break;
            }
        }
        if !ok || uses.is_empty() {
            continue;
        }
        if !temp_dead_after_control(&shader.ops, t, 1, last_use, 0) {
            continue;
        }
        for use_op in &uses {
            claimed[use_op.at] = true;
        }
        plans.push(NegPlan {
            neg_at: i,
            src: s,
            uses,
        });
    }
    if plans.is_empty() {
        return;
    }
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut replacements: Vec<(usize, Op)> = Vec::new();
    let mut removed = vec![false; shader.ops.len()];
    for plan in plans {
        let mut rewritten = Vec::with_capacity(plan.uses.len());
        let mut ok = true;
        for use_op in &plan.uses {
            let op = match use_op.kind {
                NegUseKind::Add => Op::Sub {
                    dst: use_op.dst,
                    a: use_op.other,
                    b: plan.src,
                },
                NegUseKind::Sub => Op::Add {
                    dst: use_op.dst,
                    a: use_op.other,
                    b: plan.src,
                },
                NegUseKind::Mul => {
                    let Some(neg_other) = cached_negate(shader, use_op.other, &mut negated) else {
                        ok = false;
                        break;
                    };
                    Op::Mul {
                        dst: use_op.dst,
                        a: plan.src,
                        b: neg_other,
                    }
                }
                NegUseKind::Div => {
                    let Some(neg_other) = cached_negate(shader, use_op.other, &mut negated) else {
                        ok = false;
                        break;
                    };
                    Op::Div {
                        dst: use_op.dst,
                        a: neg_other,
                        b: plan.src,
                    }
                }
            };
            rewritten.push((use_op.at, op));
        }
        if !ok {
            continue;
        }
        removed[plan.neg_at] = true;
        replacements.extend(rewritten);
    }
    if !removed.iter().any(|&r| r) {
        return;
    }
    let mut ops = std::mem::take(&mut shader.ops);
    for (at, op) in replacements {
        ops[at] = op;
    }
    let keep: Vec<bool> = removed.iter().map(|&r| !r).collect();
    shader.ops = retain_ops(ops, &keep);
}

/// One negated scalar per pass, so a shared factor adds one setup op or constant.
pub(super) fn cached_negate(
    shader: &mut CompiledShader,
    s: u16,
    cache: &mut Vec<(u16, u16)>,
) -> Option<u16> {
    if let Some(&(_, to)) = cache.iter().find(|&&(from, _)| from == s) {
        return Some(to);
    }
    let to = negate_scalar(shader, s)?;
    cache.push((s, to));
    Some(to)
}

pub(super) enum ScalarFmsubKind {
    SubTmpFrom { x: u16 },
    TmpMinus { y: u16 },
}

pub(super) struct RawScalarFmsub {
    pub(super) at: usize,
    pub(super) dst: u16,
    pub(super) a: u16,
    pub(super) b: u16,
    pub(super) kind: ScalarFmsubKind,
}

pub(super) fn scalar_fmsub_at(
    ops: &[Op],
    blocks: &[u32],
    reads: &[u32],
    targets: &[bool],
    i: usize,
) -> Option<RawScalarFmsub> {
    if i + 1 >= ops.len() || targets[i + 1] || blocks[i] != blocks[i + 1] {
        return None;
    }
    let Op::Mul { dst: tmp, a, b } = ops[i] else {
        return None;
    };
    let Op::Sub { dst, a: x, b: y } = ops[i + 1] else {
        return None;
    };
    if dst != tmp {
        let unread = reads.get(tmp as usize).copied().unwrap_or(0) == 1;
        if !unread && !value_dead_after(ops, blocks, tmp, 1, i + 1) {
            return None;
        }
    }
    if y == tmp && x != tmp {
        return Some(RawScalarFmsub {
            at: i,
            dst,
            a,
            b,
            kind: ScalarFmsubKind::SubTmpFrom { x },
        });
    }
    if x == tmp && y != tmp {
        return Some(RawScalarFmsub {
            at: i,
            dst,
            a,
            b,
            kind: ScalarFmsubKind::TmpMinus { y },
        });
    }
    None
}

/// Fuses adjacent scalar `Mul` + `Sub` into one `MulAdd` when one operand can be negated at
/// draw level: `x - a*b` becomes `a*(-b) + x` and `a*b - y` becomes `a*b + (-y)`.
#[inline(never)]
pub(super) fn fuse_scalar_fmsub_sites(shader: &mut CompiledShader) {
    if !shader
        .ops
        .windows(2)
        .any(|w| matches!((w[0], w[1]), (Op::Mul { .. }, Op::Sub { .. })))
    {
        return;
    }
    let blocks = block_ids(&shader.ops);
    let reads = count_reads(&shader.ops, shader.num_regs);
    let targets = collect_jump_targets(&shader.ops);
    // The smoothstep lowering has a `Mul`+`Sub` tail that its own pass folds; leave it intact.
    let mut in_smoothstep = Vec::new();
    if has_smoothstep_candidate(&shader.ops) {
        let mut written = vec![false; shader.num_regs];
        for op in &shader.ops {
            mark_writes(op, &mut written, true);
        }
        in_smoothstep.resize(shader.ops.len(), false);
        let mut k = 0;
        while k < shader.ops.len() {
            if let Some((_, len)) =
                match_smoothstep(&shader.ops, &targets, &written, &shader.const_inits, k)
            {
                for slot in &mut in_smoothstep[k..k + len] {
                    *slot = true;
                }
                k += len;
            } else {
                k += 1;
            }
        }
    }
    let mut raws = Vec::new();
    let mut i = 0;
    while i + 1 < shader.ops.len() {
        if in_smoothstep.get(i).copied().unwrap_or(false)
            || in_smoothstep.get(i + 1).copied().unwrap_or(false)
        {
            i += 1;
            continue;
        }
        match scalar_fmsub_at(&shader.ops, &blocks, &reads, &targets, i) {
            Some(site) => {
                raws.push(site);
                i += 2;
            }
            None => i += 1,
        }
    }
    if raws.is_empty() {
        return;
    }
    let mut negated: Vec<(u16, u16)> = Vec::new();
    let mut replacements: Vec<(usize, Op)> = Vec::with_capacity(raws.len());
    for raw in raws {
        let op = match raw.kind {
            ScalarFmsubKind::SubTmpFrom { x } => {
                if let Some(nb) = cached_negate(shader, raw.b, &mut negated) {
                    Op::MulAdd {
                        dst: raw.dst,
                        a: raw.a,
                        b: nb,
                        c: x,
                    }
                } else if let Some(na) = cached_negate(shader, raw.a, &mut negated) {
                    Op::MulAdd {
                        dst: raw.dst,
                        a: na,
                        b: raw.b,
                        c: x,
                    }
                } else {
                    continue;
                }
            }
            ScalarFmsubKind::TmpMinus { y } => {
                let Some(ny) = cached_negate(shader, y, &mut negated) else {
                    continue;
                };
                Op::MulAdd {
                    dst: raw.dst,
                    a: raw.a,
                    b: raw.b,
                    c: ny,
                }
            }
        };
        replacements.push((raw.at, op));
    }
    if replacements.is_empty() {
        return;
    }
    let ops = std::mem::take(&mut shader.ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut next = 0;
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some(&(at, op)) = replacements.get(next).filter(|&&(at, _)| at == i) {
            debug_assert_eq!(at, i);
            remap[i + 1] = out.len() as u32;
            out.push(op);
            next += 1;
            i += 2;
            continue;
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
}

/// The vector opcode a scalar op coalesces into, so clustering only groups like with like.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VectorKey {
    Mov,
    MaskedMov,
    Select,
    MulAdd,
    MaskedMulAdd,
    Bin(VecBinOp),
    Un(VecUnOp),
}

pub(super) fn vector_key(op: &Op) -> Option<VectorKey> {
    match *op {
        Op::Mov { .. } => Some(VectorKey::Mov),
        Op::MaskedMov { .. } => Some(VectorKey::MaskedMov),
        Op::Select { .. } => Some(VectorKey::Select),
        Op::MulAdd { .. } => Some(VectorKey::MulAdd),
        Op::MaskedMulAdd { .. } => Some(VectorKey::MaskedMulAdd),
        _ => {
            if let Some((kind, _, _, _)) = bin_parts(*op) {
                return Some(VectorKey::Bin(kind));
            }
            un_parts(*op).map(|(kind, _, _)| VectorKey::Un(kind))
        }
    }
}

pub(super) fn vector_dst(op: &Op) -> Option<u16> {
    match *op {
        Op::Mov { dst, .. }
        | Op::MaskedMov { dst, .. }
        | Op::Select { dst, .. }
        | Op::MulAdd { dst, .. }
        | Op::MaskedMulAdd { dst, .. } => Some(dst),
        _ => bin_parts(*op)
            .map(|p| p.1)
            .or_else(|| un_parts(*op).map(|p| p.1)),
    }
}

/// Ops a reordering must not cross: control flow, masked regions, memory, samples, and
/// derivatives, whose results depend on the lanes and positions around them.
pub(super) fn is_reorder_barrier(op: &Op) -> bool {
    op.is_control()
        || op.is_sampler()
        || matches!(
            op,
            Op::Discard
                | Op::StoreOutput { .. }
                | Op::StoreRegIndexed { .. }
                | Op::LoadRegIndexed { .. }
                | Op::DfDx { .. }
                | Op::DfDy { .. }
                | Op::Fwidth { .. }
        )
}

/// True when moving `ops[from]` to `to` (which shifts `to..from` right) has no read/write
/// conflict with any op it crosses.
pub(super) fn can_move_before(ops: &[Op], from: usize, to: usize) -> bool {
    let mut reads = SmallRegs::new();
    let mut writes = SmallRegs::new();
    reads.collect_from(&ops[from], false);
    writes.collect_from(&ops[from], true);
    for op in &ops[to..from] {
        if reads.iter().any(|r| op.writes_reg(r)) {
            return false;
        }
        if writes.iter().any(|r| op.reads_reg(r)) {
            return false;
        }
        if writes.iter().any(|r| op.writes_reg(r)) {
            return false;
        }
    }
    true
}

/// Up to four registers on the stack, spilling only for an unusually wide op.
pub(super) struct SmallRegs {
    pub(super) inline: [u16; 4],
    pub(super) len: usize,
    pub(super) spill: Vec<u16>,
}

impl SmallRegs {
    pub(super) fn new() -> Self {
        Self {
            inline: [0; 4],
            len: 0,
            spill: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, r: u16) {
        if self.len < self.inline.len() {
            self.inline[self.len] = r;
        } else {
            self.spill.push(r);
        }
        self.len += 1;
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        self.inline[..self.len.min(self.inline.len())]
            .iter()
            .copied()
            .chain(self.spill.iter().copied())
    }

    #[optimize(size)]
    pub(super) fn collect_from(&mut self, op: &Op, writes: bool) {
        macro_rules! one {
            ($r:expr) => {
                self.push($r)
            };
        }
        macro_rules! range {
            ($b:expr, $n:expr) => {
                for k in 0..$n {
                    self.push($b.wrapping_add(k as u16));
                }
            };
        }
        if writes {
            op_writes!(op, one, range);
        } else {
            op_reads!(op, one, range);
        }
    }
}

/// Moves compatible scalar ops next to each other inside `lo..hi` so `vectorize_runs` can pack
/// them. Each candidate is only moved past ops with no dependency, and only when the resulting
/// run actually coalesces into a form `accept` admits.
#[optimize(size)]
pub(super) fn cluster_block(
    ops: &mut [Op],
    lo: usize,
    hi: usize,
    window: usize,
    accept: fn(&Op) -> bool,
) {
    let mut i = lo;
    while i < hi {
        let (Some(key), Some(base)) = (vector_key(&ops[i]), vector_dst(&ops[i])) else {
            i += 1;
            continue;
        };
        let mut end = i + 1;
        while end < hi && end - i < 4 {
            let expected = base.wrapping_add((end - i) as u16);
            let limit = (end + window).min(hi);
            let mut next = None;
            for j in end..limit {
                if vector_key(&ops[j]) != Some(key) || vector_dst(&ops[j]) != Some(expected) {
                    continue;
                }
                if !can_move_before(ops, j, end) {
                    continue;
                }
                ops[end..=j].rotate_right(1);
                let width = end + 1 - i;
                if try_vectorize(&ops[i..end + 1]).is_some_and(|op| accept(&op))
                    || vectorize_shared_mul_add(&ops[i..end + 1], width as u8, width as u16)
                        .is_some_and(|[first, second]| accept(&first) && accept(&second))
                {
                    next = Some(end + 1);
                    break;
                }
                ops[end..=j].rotate_left(1);
            }
            match next {
                Some(advanced) => end = advanced,
                None => break,
            }
        }
        i = end.max(i + 1);
    }
}

/// Reorders same-opcode scalar ops with consecutive destinations within each straight-line block,
/// so the vector pass sees runs the frontend interleaved with other lanes' work.
#[cfg(test)]
#[inline(never)]
pub(super) fn cluster_for_vectorization(ops: &[Op]) -> Vec<Op> {
    cluster_for_vectorization_owned(ops.to_vec())
}

#[inline(never)]
pub(super) fn cluster_for_vectorization_owned(ops: Vec<Op>) -> Vec<Op> {
    cluster_for_vectorization_filtered_owned(ops, |_| true)
}

#[inline(never)]
pub(super) fn cluster_for_vectorization_filtered_owned(
    mut ops: Vec<Op>,
    accept: fn(&Op) -> bool,
) -> Vec<Op> {
    const WINDOW: usize = 24;
    let has_jumps = ops.iter().any(|op| op.jump_target().is_some());
    let targets = if has_jumps {
        collect_jump_targets(&ops)
    } else {
        Vec::new()
    };
    let mut start = 0usize;
    for i in 0..ops.len() {
        if has_jumps && targets[i] && i > start {
            cluster_block(&mut ops, start, i, WINDOW, accept);
            start = i;
        }
        if is_reorder_barrier(&ops[i]) {
            let end = i + 1;
            if end > start {
                cluster_block(&mut ops, start, end, WINDOW, accept);
            }
            start = end;
        }
    }
    if start < ops.len() {
        let end = ops.len();
        cluster_block(&mut ops, start, end, WINDOW, accept);
    }
    ops
}

/// Coalesces runs of 4, 3, or 2 consecutive vectorizable ops (with no jump into the middle).
#[cfg(test)]
#[inline(never)]
pub(super) fn vectorize_runs(ops: &[Op]) -> Vec<Op> {
    vectorize_runs_owned(ops.to_vec())
}

#[inline(never)]
pub(super) fn vectorize_runs_owned(ops: Vec<Op>) -> Vec<Op> {
    vectorize_runs_filtered_owned(ops, |_| true)
}

#[inline(never)]
#[optimize(size)]
pub(super) fn vectorize_runs_filtered_owned(mut ops: Vec<Op>, accept: fn(&Op) -> bool) -> Vec<Op> {
    let len = ops.len();
    let has_jumps = ops.iter().any(|op| op.jump_target().is_some());
    let targets = if has_jumps {
        collect_jump_targets(&ops)
    } else {
        Vec::new()
    };
    let mut remap = if has_jumps {
        vec![0u32; len + 1]
    } else {
        Vec::new()
    };
    let mut j = 0;
    let mut out = 0usize;
    while j < len {
        if has_jumps {
            remap[j] = out as u32;
        }
        let mut matched: Option<(usize, Op, Option<Op>)> = None;
        for width in [4usize, 3, 2] {
            let end = j + width;
            if end <= len && (!has_jumps || !targets[j + 1..end].contains(&true)) {
                if let Some(fused) = try_vectorize(&ops[j..end]).filter(&accept) {
                    matched = Some((end, fused, None));
                    break;
                }
                if let Some([first, second]) =
                    vectorize_shared_mul_add(&ops[j..end], width as u8, width as u16)
                        .filter(|[first, second]| accept(first) && accept(second))
                {
                    matched = Some((end, first, Some(second)));
                    break;
                }
            }
        }
        if let Some((end, first, second)) = matched {
            if has_jumps {
                for slot in &mut remap[j + 1..end] {
                    *slot = out as u32;
                }
            }
            ops[out] = first;
            out += 1;
            if let Some(second) = second {
                ops[out] = second;
                out += 1;
            }
            j = end;
        } else {
            let op = ops[j];
            ops[out] = op;
            out += 1;
            j += 1;
        }
    }
    ops.truncate(out);
    if has_jumps {
        remap[len] = out as u32;
        remap_targets(&mut ops, &remap);
    }
    ops
}

/// Vector forms the packed VM, tape, and vertex fast plan all evaluate: setup ops may be inlined
/// into a micro tape, whose encoder rejects other vector shapes and would drop the tape.
pub(super) fn setup_vector_ok(op: &Op) -> bool {
    match *op {
        Op::VecMov { .. } | Op::VecFmadd { .. } | Op::VecFmaddS { .. } => true,
        Op::VecBin { op, .. } => matches!(op, VecBinOp::Add | VecBinOp::Sub | VecBinOp::Mul),
        Op::VecBinS { op, .. } => {
            matches!(
                op,
                VecBinOp::Add | VecBinOp::Sub | VecBinOp::SubR | VecBinOp::Mul
            )
        }
        _ => false,
    }
}

/// Packs runs of uniform-only scalar setup ops into the vector forms the tape encodes, so a
/// draw-level uniform expression like `u_color * u_opacity` runs as one vector multiply per batch
/// instead of one op per lane.
#[inline(never)]
pub(super) fn vectorize_setup_ops(shader: &mut CompiledShader) {
    if shader.setup_ops.len() < 2 {
        return;
    }
    let ops = std::mem::take(&mut shader.setup_ops);
    let clustered = cluster_for_vectorization_filtered_owned(ops, setup_vector_ok);
    shader.setup_ops = vectorize_runs_filtered_owned(clustered, setup_vector_ok);
}

/// True when lane `k` of the chain multiplies the same two contiguous vec3 ranges as `Dot3`
/// would; multiplication commutes, so either factor order is accepted per lane.
pub(super) fn dot_lane(a0: u16, b0: u16, k: u16, a: u16, b: u16) -> bool {
    (a == a0.wrapping_add(k) && b == b0.wrapping_add(k))
        || (a == b0.wrapping_add(k) && b == a0.wrapping_add(k))
}

/// Fuses `Mul(a0, b0)` + `MulAdd(a1, b1, d0)` + `MulAdd(a2, b2, d1)` into one `Dot3` when the
/// factors walk two contiguous vec3 ranges and both partial sums are dead after the chain.
pub(super) fn try_fuse_dot3(first: Op, second: Op, third: Op, use_count: &[u32]) -> Option<Op> {
    let Op::Mul {
        dst: d0,
        a: a0,
        b: b0,
    } = first
    else {
        return None;
    };
    let (d1, a1, b1, c1) = match second {
        Op::MulAdd { dst, a, b, c } => (dst, a, b, c),
        _ => return None,
    };
    let (d2, a2, b2, c2) = match third {
        Op::MulAdd { dst, a, b, c } => (dst, a, b, c),
        _ => return None,
    };
    if c1 != d0 || c2 != d1 || d0 == d1 || d2 == d0 || d2 == d1 {
        return None;
    }
    if !dot_lane(a0, b0, 1, a1, b1) || !dot_lane(a0, b0, 2, a2, b2) {
        return None;
    }
    // Each partial sum is read only by the next link; any other read keeps the chain scalar.
    if use_count.get(d0 as usize).copied().unwrap_or(0) != 1
        || use_count.get(d1 as usize).copied().unwrap_or(0) != 1
    {
        return None;
    }
    // `Dot3` reads all six factors before writing `dst`, so a range that names a partial sum
    // would read the value the scalar chain had already overwritten.
    let overlaps = |r: u16| r >= a0 && r < a0.wrapping_add(3) || r >= b0 && r < b0.wrapping_add(3);
    if overlaps(d0) || overlaps(d1) {
        return None;
    }
    Some(Op::Dot3 {
        dst: d2,
        a: a0,
        b: b0,
    })
}

/// Fuses `MulAdd(a0, b0, c0)` + `MulAdd(a1, b1, d0)` + `MulAdd(a2, b2, d1)` over two contiguous
/// vec3 ranges into `Dot3` plus one `Add` for the initial addend.
pub(super) fn try_fuse_dot3_add(
    first: Op,
    second: Op,
    third: Op,
    use_count: &[u32],
) -> Option<[Op; 2]> {
    let Op::MulAdd {
        dst: d0,
        a: a0,
        b: b0,
        c: c0,
    } = first
    else {
        return None;
    };
    let Op::MulAdd {
        dst: d1,
        a: a1,
        b: b1,
        c: c1,
    } = second
    else {
        return None;
    };
    let Op::MulAdd {
        dst: d2,
        a: a2,
        b: b2,
        c: c2,
    } = third
    else {
        return None;
    };
    if c1 != d0 || c2 != d1 || d0 == d1 || d2 == c0 {
        return None;
    }
    if !dot_lane(a0, b0, 1, a1, b1) || !dot_lane(a0, b0, 2, a2, b2) {
        return None;
    }
    if use_count.get(d0 as usize).copied().unwrap_or(0) != 1
        || use_count.get(d1 as usize).copied().unwrap_or(0) != 1
    {
        return None;
    }
    let overlaps = |r: u16| r >= a0 && r < a0.wrapping_add(3) || r >= b0 && r < b0.wrapping_add(3);
    if overlaps(d0) || overlaps(d1) {
        return None;
    }
    Some([
        Op::Dot3 {
            dst: d2,
            a: a0,
            b: b0,
        },
        Op::Add {
            dst: d2,
            a: d2,
            b: c0,
        },
    ])
}

/// Rewrites every adjacent `Mul`/`MulAdd`/`MulAdd` chain into one `Dot3`, retargeting jumps.
#[inline(never)]
pub(super) fn fuse_dot3(ops: Vec<Op>, use_count: &[u32]) -> Vec<Op> {
    // A `Mul`+two-`MulAdd` or three-`MulAdd` window is the only shape that can fuse.
    let has_mul = ops.iter().any(|op| matches!(op, Op::Mul { .. }));
    let has_mul_add = ops.iter().any(|op| matches!(op, Op::MulAdd { .. }));
    let has_chain = ops.windows(3).any(|w| {
        matches!(
            (w[0], w[1], w[2]),
            (Op::MulAdd { .. }, Op::MulAdd { .. }, Op::MulAdd { .. })
        )
    });
    if !(has_mul && has_mul_add) && !has_chain {
        return ops;
    }
    let targets = collect_jump_targets(&ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if i + 2 < ops.len() && !targets[i + 1] && !targets[i + 2] {
            if let Some(fused) = try_fuse_dot3(ops[i], ops[i + 1], ops[i + 2], use_count) {
                remap[i + 1] = out.len() as u32;
                remap[i + 2] = out.len() as u32;
                out.push(fused);
                i += 3;
                continue;
            }
            if let Some([dot, add]) = try_fuse_dot3_add(ops[i], ops[i + 1], ops[i + 2], use_count) {
                remap[i + 1] = out.len() as u32;
                remap[i + 2] = out.len() as u32;
                out.push(dot);
                out.push(add);
                i += 3;
                continue;
            }
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}
