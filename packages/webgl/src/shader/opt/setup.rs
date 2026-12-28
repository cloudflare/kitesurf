// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Setup-op folding, constant tracking, tuple canonicalization, and dead setup elimination.

use super::*;

/// Marks `slot` in `set` when it exists.
pub(super) fn set_flag(set: &mut [bool], r: u16, value: bool) {
    if let Some(slot) = set.get_mut(r as usize) {
        *slot = value;
    }
}

/// Marks every register `op` reads in `flags`.
#[inline]
pub(super) fn mark_reads(op: &Op, flags: &mut [bool], value: bool) {
    op.mark_reads_into(flags, value);
}

/// Marks every register `op` writes in `flags`.
#[inline]
pub(super) fn mark_writes(op: &Op, flags: &mut [bool], value: bool) {
    op.mark_writes_into(flags, value);
}

/// At most four registers per tracked op: scalar ops write one and vector ops 2..=4.
pub(super) const MAX_TRACKED_WRITES: usize = 4;

pub(super) fn push_result(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    bits: u32,
) {
    match out.get_mut(*len) {
        Some(slot) => {
            *slot = (dst, bits);
            *len += 1;
        }
        None => *valid = false,
    }
}

pub(super) fn push_unary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    x: Option<u32>,
    f: impl Fn(f32) -> f32,
) {
    match x {
        Some(x) => push_result(out, len, valid, dst, f(f32::from_bits(x)).to_bits()),
        None => *valid = false,
    }
}

pub(super) fn push_binary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    a: Option<u32>,
    b: Option<u32>,
    f: impl Fn(f32, f32) -> f32,
) {
    match (a, b) {
        (Some(a), Some(b)) => {
            push_result(
                out,
                len,
                valid,
                dst,
                f(f32::from_bits(a), f32::from_bits(b)).to_bits(),
            );
        }
        _ => *valid = false,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_ternary(
    out: &mut [(u16, u32); MAX_TRACKED_WRITES],
    len: &mut usize,
    valid: &mut bool,
    dst: u16,
    a: Option<u32>,
    b: Option<u32>,
    c: Option<u32>,
    f: impl Fn(f32, f32, f32) -> f32,
) {
    match (a, b, c) {
        (Some(a), Some(b), Some(c)) => {
            let v = f(f32::from_bits(a), f32::from_bits(b), f32::from_bits(c));
            push_result(out, len, valid, dst, v.to_bits());
        }
        _ => *valid = false,
    }
}

pub(super) fn bin_const(a: f32, b: f32, op: VecBinOp) -> Option<f32> {
    match op {
        VecBinOp::Add => Some(a + b),
        VecBinOp::Sub => Some(a - b),
        VecBinOp::Mul => Some(a * b),
        VecBinOp::Div => Some(a / b),
        VecBinOp::Min | VecBinOp::Max => None,
        // `a` is the edge and `b` the x operand of `step(edge, x)`; NaN compares false.
        VecBinOp::Step => Some(if b >= a { 1.0 } else { 0.0 }),
        VecBinOp::StepR => Some(if a >= b { 1.0 } else { 0.0 }),
        // `a` is the lane operand and `b` the shared scalar: `splat - x` and `splat / x`.
        VecBinOp::SubR => Some(b - a),
        VecBinOp::DivR => Some(b / a),
    }
}

pub(super) fn un_const(a: f32, op: VecUnOp) -> Option<f32> {
    match op {
        VecUnOp::Neg => Some(-a),
        VecUnOp::Abs => Some(a.abs()),
        VecUnOp::Sqrt => Some(a.sqrt()),
        VecUnOp::Floor => Some(a.floor()),
        VecUnOp::Fract => Some(a - a.floor()),
        VecUnOp::Exp => Some(a.exp()),
        VecUnOp::Exp2 => Some(a.exp2()),
        VecUnOp::Sin => Some(a.sin()),
        VecUnOp::Cos => Some(a.cos()),
    }
}

/// True when a lane-ascending run may read `src..src + n` while writing `dst..dst + n` in place.
pub(super) fn ranges_ok(dst: u16, src: u16, n: u16) -> bool {
    let (d, s, n) = (u32::from(dst), u32::from(src), u32::from(n));
    s >= d || s + n <= d
}

/// Evaluates one pure scalar or vector op over known constant bits, updating `known` in place.
/// Unsupported ops or unknown inputs leave every written register unknown.
#[inline(never)]
pub(super) fn track_constant_op(op: Op, known: &mut RegMap<u32>) {
    if !op.writes_any() {
        return;
    }
    let mut results = [(0u16, 0u32); MAX_TRACKED_WRITES];
    let mut n = 0usize;
    let mut valid = true;
    match op {
        Op::Mov { dst, src } | Op::BitCast { dst, src, .. } => match known.get(src) {
            Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
            None => valid = false,
        },
        Op::Neg { dst, src } => {
            push_unary(&mut results, &mut n, &mut valid, dst, known.get(src), |x| {
                -x
            });
        }
        Op::Abs { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::abs,
            );
        }
        Op::Floor { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::floor,
            );
        }
        Op::Fract { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                |x: f32| x - x.floor(),
            );
        }
        Op::Sqrt { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::sqrt,
            );
        }
        Op::Trunc { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::trunc,
            );
        }
        Op::Ceil { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::ceil,
            );
        }
        Op::Round { dst, src } => {
            push_unary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(src),
                f32::round_ties_even,
            );
        }
        Op::Add { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x + y,
            );
        }
        Op::Sub { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x - y,
            );
        }
        Op::Mul { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x * y,
            );
        }
        Op::Div { dst, a, b } => {
            push_binary(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                known.get(a),
                known.get(b),
                |x, y| x / y,
            );
        }
        Op::MulAdd { dst, a, b, c } => push_ternary(
            &mut results,
            &mut n,
            &mut valid,
            dst,
            known.get(a),
            known.get(b),
            known.get(c),
            |a, b, c| a * b + c,
        ),
        Op::Select { dst, cond, t, f } => match known.get(cond) {
            Some(0) => match known.get(f) {
                Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
                None => valid = false,
            },
            Some(u32::MAX) => match known.get(t) {
                Some(v) => push_result(&mut results, &mut n, &mut valid, dst, v),
                None => valid = false,
            },
            _ => valid = false,
        },
        Op::IntBin { dst, op, a, b } => match (known.get(a), known.get(b)) {
            (Some(x), Some(y)) => push_result(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                eval_int_bin(op, x, y),
            ),
            _ => valid = false,
        },
        Op::IntUn { dst, op, src } => match known.get(src) {
            Some(x) => push_result(&mut results, &mut n, &mut valid, dst, eval_int_un(op, x)),
            None => valid = false,
        },
        Op::BitBin { dst, op, a, b } => match (known.get(a), known.get(b)) {
            (Some(x), Some(y)) => push_result(
                &mut results,
                &mut n,
                &mut valid,
                dst,
                eval_bit_bin(op, x, y),
            ),
            _ => valid = false,
        },
        Op::BitUn { dst, op, src } => match known.get(src) {
            Some(x) => push_result(&mut results, &mut n, &mut valid, dst, eval_bit_un(op, x)),
            None => valid = false,
        },
        Op::VecMov { count, dst, src } => {
            if !ranges_ok(dst, src, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    match known.get(src.wrapping_add(k)) {
                        Some(v) => {
                            push_result(&mut results, &mut n, &mut valid, dst.wrapping_add(k), v)
                        }
                        None => valid = false,
                    }
                }
            }
        }
        Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } => {
            if !ranges_ok(dst, a, u16::from(count)) || !ranges_ok(dst, b, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    let x = known.get(a.wrapping_add(k));
                    let y = known.get(b.wrapping_add(k));
                    match (x, y) {
                        (Some(x), Some(y)) => {
                            match bin_const(f32::from_bits(x), f32::from_bits(y), op) {
                                Some(v) => {
                                    push_result(
                                        &mut results,
                                        &mut n,
                                        &mut valid,
                                        dst.wrapping_add(k),
                                        v.to_bits(),
                                    );
                                }
                                None => valid = false,
                            }
                        }
                        _ => valid = false,
                    }
                }
            }
        }
        Op::VecBinS {
            op,
            count,
            dst,
            a,
            s,
        } => {
            if !ranges_ok(dst, a, u16::from(count)) {
                valid = false;
            } else {
                let scalar = known.get(s);
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    let x = known.get(a.wrapping_add(k));
                    match (x, scalar) {
                        (Some(x), Some(y)) => {
                            match bin_const(f32::from_bits(x), f32::from_bits(y), op) {
                                Some(v) => {
                                    push_result(
                                        &mut results,
                                        &mut n,
                                        &mut valid,
                                        dst.wrapping_add(k),
                                        v.to_bits(),
                                    );
                                }
                                None => valid = false,
                            }
                        }
                        _ => valid = false,
                    }
                }
            }
        }
        Op::VecUn {
            op,
            count,
            dst,
            src,
        } => {
            if !ranges_ok(dst, src, u16::from(count)) {
                valid = false;
            } else {
                for k in 0..u16::from(count) {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    match known.get(src.wrapping_add(k)) {
                        Some(bits) => match un_const(f32::from_bits(bits), op) {
                            Some(v) => {
                                push_result(
                                    &mut results,
                                    &mut n,
                                    &mut valid,
                                    dst.wrapping_add(k),
                                    v.to_bits(),
                                );
                            }
                            None => valid = false,
                        },
                        None => valid = false,
                    }
                }
            }
        }
        _ => valid = false,
    }
    op.for_each_write(|r| known.remove(r));
    if valid {
        for &(r, v) in results.iter().take(n) {
            known.set_in_range(r, v);
        }
    }
}

/// The bit value every register holds at draw time, from `const_inits` and `setup_ops`.
#[inline(never)]
pub(super) fn dense_reg_values(shader: &CompiledShader, written_in_ops: &[bool]) -> RegMap<u32> {
    let mut known = RegMap::new(shader.num_regs);
    fill_dense_reg_values(shader, written_in_ops, &mut known);
    known
}

/// Fills `known` with the draw-time bit value of every register, reusing the table's allocation.
pub(super) fn fill_dense_reg_values(
    shader: &CompiledShader,
    written_in_ops: &[bool],
    known: &mut RegMap<u32>,
) {
    known.reset(shader.num_regs);
    for &(r, v) in &shader.const_inits {
        if !written_in_ops.get(r as usize).copied().unwrap_or(true) {
            known.insert(r, v.to_bits());
        }
    }
    for op in &shader.setup_ops {
        track_constant_op(*op, known);
    }
}

/// Compatibility wrapper for `reduction.rs`, whose signatures take std `HashMap`.
#[inline(never)]
pub(super) fn constant_reg_values(
    shader: &CompiledShader,
    written_in_ops: &[bool],
) -> HashMap<u16, u32> {
    dense_reg_values(shader, written_in_ops).iter().collect()
}

#[inline(never)]
pub(super) fn fold_setup_value(op: Op, known: &RegMap<u32>) -> Option<(u16, u32)> {
    let v = |r| {
        known
            .get(r)
            .map(|bits| Lane4::splat_f32(f32::from_bits(bits)))
    };
    let (dst, result) = match op {
        Op::Mov { dst, src } => (dst, v(src)?),
        Op::Neg { dst, src } => (dst, v(src)?.neg()),
        Op::Abs { dst, src } => (dst, v(src)?.abs()),
        Op::Floor { dst, src } => (dst, v(src)?.floor()),
        Op::Fract { dst, src } => (dst, v(src)?.fract()),
        Op::Sqrt { dst, src } => (dst, v(src)?.sqrt()),
        Op::Rsqrt { dst, src } => (dst, v(src)?.rsqrt()),
        Op::Sin { dst, src } => (dst, v(src)?.sin()),
        Op::Cos { dst, src } => (dst, v(src)?.cos()),
        Op::Exp2 { dst, src } => (dst, v(src)?.exp2()),
        Op::Log2 { dst, src } => (dst, v(src)?.log2()),
        Op::Add { dst, a, b } => (dst, v(a)?.add(v(b)?)),
        Op::Sub { dst, a, b } => (dst, v(a)?.sub(v(b)?)),
        Op::Mul { dst, a, b } => (dst, v(a)?.mul(v(b)?)),
        Op::Div { dst, a, b } => (dst, v(a)?.div(v(b)?)),
        Op::MulAdd { dst, a, b, c } => (dst, v(a)?.mul(v(b)?).add(v(c)?)),
        Op::Min { dst, a, b } => (dst, v(a)?.min(v(b)?)),
        Op::Max { dst, a, b } => (dst, v(a)?.max(v(b)?)),
        Op::Clamp { dst, x, lo, hi } => (dst, v(x)?.max(v(lo)?).min(v(hi)?)),
        Op::Lt { dst, a, b } => (dst, v(a)?.lt(v(b)?)),
        Op::Le { dst, a, b } => (dst, v(a)?.le(v(b)?)),
        Op::Gt { dst, a, b } => (dst, v(a)?.gt(v(b)?)),
        Op::Ge { dst, a, b } => (dst, v(a)?.ge(v(b)?)),
        Op::Eq { dst, a, b } => (dst, v(a)?.eq(v(b)?)),
        Op::Ne { dst, a, b } => (dst, v(a)?.ne(v(b)?)),
        Op::And { dst, a, b } => (dst, v(a)?.and(v(b)?)),
        Op::Or { dst, a, b } => (dst, v(a)?.or(v(b)?)),
        Op::Not { dst, src } => (dst, v(src)?.not()),
        Op::Select { dst, cond, t, f } => (dst, Lane4::select(v(cond)?, v(t)?, v(f)?)),
        Op::Pow { dst, a, b } => (dst, v(a)?.pow(v(b)?)),
        Op::Atan2 { dst, y, x } => (dst, v(y)?.atan2(v(x)?)),
        Op::IntBin { dst, op, a, b } => {
            return Some((dst, eval_int_bin(op, known.get(a)?, known.get(b)?)));
        }
        Op::IntUn { dst, op, src } => {
            return Some((dst, eval_int_un(op, known.get(src)?)));
        }
        Op::BitCast { dst, src, .. } => return Some((dst, known.get(src)?)),
        Op::BitBin { dst, op, a, b } => {
            return Some((dst, eval_bit_bin(op, known.get(a)?, known.get(b)?)));
        }
        Op::BitUn { dst, op, src } => {
            return Some((dst, eval_bit_un(op, known.get(src)?)));
        }
        _ => return None,
    };
    Some((dst, result.to_bits()[0]))
}

#[inline(never)]
#[optimize(size)]
pub(super) fn optimize_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.setup_ops.iter().any(|op| op.is_control()) {
        return;
    }
    if shader.setup_ops.is_empty() {
        prune_dead_inits(shader, scratch);
        return;
    }
    let n = shader.num_regs;
    let mut setup_writes = vec![0usize; n];
    let mut body_writes = vec![false; n];
    let mut initialised = vec![false; n];
    let mut init_counts = vec![0usize; n];
    let mut ranged = vec![false; n];
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        set_flag(&mut initialised, r, true);
        init_counts[r as usize] += 1;
    }
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            setup_writes[r as usize] += 1;
        }
    }
    for op in &shader.ops {
        mark_writes(op, &mut body_writes, true);
    }
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        op.for_each_range(|base, len| {
            for i in 0..len {
                set_flag(&mut ranged, base.wrapping_add(i as u16), true);
            }
        });
    }
    let mut known = RegMap::new(n);
    let mut canonical: FxHashMap<u32, u16> = FxHashMap::default();
    for &(r, value) in &shader.const_inits {
        let i = r as usize;
        if setup_writes[i] == 0 && !body_writes[i] && init_counts[i] == 1 {
            known.insert(r, value.to_bits());
            canonical.entry(value.to_bits()).or_insert(r);
        }
    }
    let mut seen = vec![false; n];
    let mut aliases = RegMap::new(n);
    let mut kept = Vec::with_capacity(shader.setup_ops.len());
    for mut op in std::mem::take(&mut shader.setup_ops) {
        mark_reads(&op, &mut seen, true);
        {
            let mut map = ScalarReadState::new(ScalarReadMap::Regs(&aliases));
            op.for_each_scalar_read_mut(&mut map);
        }
        if let Some((dst, bits)) = fold_setup_value(op, &known) {
            let i = dst as usize;
            if setup_writes[i] == 1 && !body_writes[i] && !initialised[i] && !ranged[i] && !seen[i]
            {
                let target = *canonical.entry(bits).or_insert_with(|| {
                    shader.const_inits.push((dst, f32::from_bits(bits)));
                    known.insert(dst, bits);
                    dst
                });
                aliases.insert(dst, target);
                continue;
            }
        }
        kept.push(op);
    }
    shader.setup_ops = kept;
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&aliases));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    for _ in 0..4 {
        let mut changed = propagate_copies(&mut shader.setup_ops, scratch);
        changed |= dedupe_setup_ops(shader, scratch);
        changed |= eliminate_dead_setup_ops(shader, scratch);
        if !changed {
            break;
        }
    }
    prune_dead_inits(shader, scratch);
}

/// CSEs pure `setup_ops` and drops copies whose destination is not part of a register range.
#[inline(never)]
#[optimize(size)]
pub(super) fn dedupe_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) -> bool {
    if shader.setup_ops.is_empty() || shader.setup_ops.iter().any(|op| op.jump_target().is_some()) {
        return false;
    }
    let n = shader.num_regs;
    let mut changed = eliminate_common_subexprs(&mut shader.setup_ops, n, scratch);
    if !shader
        .setup_ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. }))
    {
        return changed;
    }
    let mut ranged = vec![false; n];
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        op.for_each_range(|base, len| {
            for k in 0..len {
                set_flag(&mut ranged, base.wrapping_add(k as u16), true);
            }
        });
    }
    let mut initialised = vec![false; n];
    let inits = shader.const_inits.iter().map(|&(r, _)| r);
    for r in inits.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut initialised, r, true);
    }
    let mut setup_writes = vec![0u32; n];
    let mut last_setup_write: Vec<Option<usize>> = vec![None; n];
    let mut writes = Vec::new();
    for (i, op) in shader.setup_ops.iter().enumerate() {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if let Some(slot) = setup_writes.get_mut(r as usize) {
                *slot += 1;
            }
            if let Some(slot) = last_setup_write.get_mut(r as usize) {
                *slot = Some(i);
            }
        }
    }
    let mut op_writes = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut op_writes, true);
    }
    let mut setup_reads = vec![0u32; n];
    for op in &shader.setup_ops {
        op.bump_reads_into(&mut setup_reads);
    }
    let mut alias = RegMap::new(n);
    for (i, op) in shader.setup_ops.iter().enumerate() {
        if let Op::Mov { dst, src } = *op {
            let d = dst as usize;
            // The copied source must keep its setup value for the whole draw.
            let src_stable = !op_writes.get(src as usize).copied().unwrap_or(true)
                && match last_setup_write.get(src as usize).copied() {
                    Some(Some(last)) => last < i,
                    Some(None) => true,
                    None => false,
                };
            // A copy read by another setup op stays; only draw-level reads may be rewritten.
            let reusable = src_stable
                && setup_reads.get(d).copied() == Some(0)
                && !ranged.get(d).copied().unwrap_or(true)
                && !initialised.get(d).copied().unwrap_or(true)
                && setup_writes.get(d).copied() == Some(1)
                && !op_writes.get(d).copied().unwrap_or(true);
            if dst != src && reusable {
                alias.insert(dst, src);
            }
        }
    }
    if alias.is_empty() {
        return changed;
    }
    for key in 0..alias.slots.len() {
        let Some(mut to) = alias.get(key as u16) else {
            continue;
        };
        for _ in 0..64 {
            match alias.get(to) {
                Some(next) if next != to => to = next,
                _ => break,
            }
        }
        alias.insert(key as u16, to);
    }
    let mut map = ScalarReadState::new(ScalarReadMap::Regs(&alias));
    for op in &mut shader.ops {
        op.for_each_scalar_read_mut(&mut map);
    }
    shader
        .setup_ops
        .retain(|op| !matches!(op, Op::Mov { dst, src } if alias.get(*dst) == Some(*src)));
    changed = true;
    changed
}

/// Packed constant-tuple key: `(len, low words, high words)` keeps the key in integer registers
/// across hash-map calls instead of spilling a `[u32; 4]` array through XMM.
pub(super) type ConstTuple = (usize, u64, u64);

#[inline]
pub(super) fn tuple_word(key: &ConstTuple, k: usize) -> u32 {
    match k {
        0 => key.1 as u32,
        1 => (key.1 >> 32) as u32,
        2 => key.2 as u32,
        _ => (key.2 >> 32) as u32,
    }
}

/// True when `key`'s `len` words match the `len`-word slice of `placed` starting at `off`.
#[inline]
pub(super) fn tuple_subrange_eq(
    placed: &ConstTuple,
    off: usize,
    len: usize,
    key: &ConstTuple,
) -> bool {
    match (off, len) {
        (0, 2) => placed.1 == key.1,
        (0, 3) => placed.1 == key.1 && (placed.2 as u32) == (key.2 as u32),
        (0, 4) => placed.1 == key.1 && placed.2 == key.2,
        (1, 2) => ((placed.1 >> 32) | (placed.2 << 32)) == key.1,
        (1, 3) => ((placed.1 >> 32) | (placed.2 << 32)) == key.1 && (placed.2 >> 32) == key.2,
        (2, 2) => placed.2 == key.1,
        _ => false,
    }
}

/// Points every read-only constant register tuple at one canonical base, adding contiguous
/// `const_inits` when the tuple only exists as separate registers, so repeated copies vanish.
#[inline(never)]
#[optimize(size)]
pub(super) fn canonicalize_constant_tuples(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if shader.ops.is_empty() {
        return;
    }
    let n = shader.num_regs;
    let Scratch {
        written: written_in_ops,
        leader: written_in_setup,
        ok: range_used,
        immutable: known,
        const_preferred: preferred,
        const_seen: seen_keys,
        const_protected: protected,
        const_canonical: canonical,
        const_scalar_preferred: scalar_preferred,
        const_scalar_canonical: scalar_canonical,
        const_keys: keys,
        const_placed: placed,
        const_created: created,
        ..
    } = scratch;
    written_in_ops.clear();
    written_in_ops.resize(n, false);
    for op in &shader.ops {
        mark_writes(op, &mut written_in_ops[..], true);
    }
    fill_dense_reg_values(shader, &written_in_ops[..], known);
    if known.is_empty() {
        return;
    }
    written_in_setup.clear();
    written_in_setup.resize(n, false);
    for op in &shader.setup_ops {
        mark_writes(op, &mut written_in_setup[..], true);
    }
    let key_of = |base: u16, len: usize| -> Option<ConstTuple> {
        if !(2..=4).contains(&len) {
            return None;
        }
        let read = |k: u16| -> Option<u32> {
            let r = base.wrapping_add(k);
            if written_in_ops.get(r as usize).copied().unwrap_or(true) {
                None
            } else {
                known.get(r)
            }
        };
        let w0 = read(0)?;
        let w1 = read(1)?;
        let lo = u64::from(w0) | (u64::from(w1) << 32);
        if len == 2 {
            return Some((2, lo, 0));
        }
        let w2 = read(2)?;
        if len == 3 {
            return Some((3, lo, u64::from(w2)));
        }
        let w3 = read(3)?;
        Some((4, lo, u64::from(w2) | (u64::from(w3) << 32)))
    };
    keys.clear();
    seen_keys.clear();
    protected.clear();
    for op in &shader.ops {
        if let Op::Dot3 { a, b, .. } = *op {
            for base in [a, b] {
                if let Some(k) = key_of(base, 3) {
                    protected.insert(k);
                }
            }
        }
        let mut op = *op;
        op.for_each_read_range_mut(|base, len| {
            if let Some(k) = key_of(*base, len) {
                if seen_keys.insert(k) {
                    keys.push(k);
                }
            }
        });
    }
    preferred.clear();
    if !keys.is_empty() {
        for start in 0..n {
            let load = |r: usize| -> Option<u32> {
                if r >= n || written_in_setup[r] || written_in_ops[r] {
                    None
                } else {
                    known.get(r as u16)
                }
            };
            let Some(w0) = load(start) else { continue };
            let Some(w1) = start.checked_add(1).and_then(load) else {
                continue;
            };
            let lo = u64::from(w0) | (u64::from(w1) << 32);
            preferred.entry((2, lo, 0)).or_insert(start as u16);
            let Some(w2) = start.checked_add(2).and_then(load) else {
                continue;
            };
            preferred
                .entry((3, lo, u64::from(w2)))
                .or_insert(start as u16);
            let Some(w3) = start.checked_add(3).and_then(load) else {
                continue;
            };
            let hi = u64::from(w2) | (u64::from(w3) << 32);
            preferred.entry((4, lo, hi)).or_insert(start as u16);
        }
    }
    canonical.clear();
    canonical.reserve(keys.len());
    placed.clear();
    placed.reserve(keys.len());
    let mut fresh = n;
    created.clear();
    created.reserve(keys.len().saturating_mul(4));
    for key in keys.iter() {
        let len = key.0;
        let base = match preferred.get(key) {
            Some(&base) => base,
            None => {
                let fits = fresh
                    .checked_add(len)
                    .is_some_and(|end| end <= u16::MAX as usize + 1);
                if !fits {
                    continue;
                }
                let base = fresh as u16;
                for k in 0..len {
                    created.push((
                        base.wrapping_add(k as u16),
                        f32::from_bits(tuple_word(key, k)),
                    ));
                }
                fresh += len;
                base
            }
        };
        canonical.insert(*key, base);
        if !placed.iter().any(|&(pb, pkey)| pb == base && pkey == *key) {
            placed.push((base, *key));
        }
    }
    // Shorter non-`Dot3` tuples may reuse a subrange of a longer packed constant block.
    for key in keys.iter() {
        if protected.contains(key) {
            continue;
        }
        let len = key.0;
        let mut best: Option<(usize, u16)> = None;
        for &(pbase, pkey) in placed.iter() {
            let plen = pkey.0;
            if plen <= len {
                continue;
            }
            for off in 0..=plen - len {
                if tuple_subrange_eq(&pkey, off, len, key) {
                    let target = pbase + off as u16;
                    if best
                        .is_none_or(|(blen, bbase)| plen > blen || (plen == blen && target < bbase))
                    {
                        best = Some((plen, target));
                    }
                }
            }
        }
        if let Some((_, target)) = best {
            canonical.insert(*key, target);
        }
    }
    for op in &mut shader.ops {
        op.for_each_read_range_mut(|base, len| {
            if let Some(key) = key_of(*base, len) {
                if let Some(&target) = canonical.get(&key) {
                    if target != *base {
                        *base = target;
                    }
                }
            }
        });
    }
    range_used.clear();
    range_used.resize(n.max(fresh), false);
    for op in &mut shader.ops {
        op.for_each_read_range_mut(|base, len| {
            for k in 0..len {
                set_flag(&mut range_used[..], base.wrapping_add(k as u16), true);
            }
        });
    }
    for op in &mut shader.setup_ops {
        op.for_each_read_range_mut(|base, len| {
            for k in 0..len {
                set_flag(&mut range_used[..], base.wrapping_add(k as u16), true);
            }
        });
    }
    scalar_preferred.clear();
    for r in 0..n.max(fresh) {
        if written_in_setup.get(r).copied().unwrap_or(false)
            || written_in_ops.get(r).copied().unwrap_or(false)
            || !range_used.get(r).copied().unwrap_or(false)
        {
            continue;
        }
        if let Some(v) = known.get(r as u16) {
            scalar_preferred.entry(v).or_insert(r as u16);
        }
    }
    for &(r, v) in &created[..] {
        if range_used.get(r as usize).copied().unwrap_or(false) {
            scalar_preferred.entry(v.to_bits()).or_insert(r);
        }
    }
    for r in 0..n {
        if written_in_setup[r] || written_in_ops[r] || range_used.get(r).copied().unwrap_or(false) {
            continue;
        }
        if let Some(v) = known.get(r as u16) {
            scalar_preferred.entry(v).or_insert(r as u16);
        }
    }
    scalar_canonical.clear();
    let mut canonical_scalar = |source: u16| -> Option<u16> {
        let bits = known.get(source)?;
        let target = match scalar_canonical.get(&bits) {
            Some(&target) => target,
            None => {
                let target = match scalar_preferred.get(&bits) {
                    Some(&target) => target,
                    None => {
                        let fits = fresh
                            .checked_add(1)
                            .is_some_and(|end| end <= u16::MAX as usize + 1);
                        if !fits {
                            return None;
                        }
                        let target = fresh as u16;
                        created.push((target, f32::from_bits(bits)));
                        fresh += 1;
                        target
                    }
                };
                scalar_canonical.insert(bits, target);
                target
            }
        };
        Some(target)
    };
    {
        let mut visit = |r: &mut u16| {
            let source = *r;
            if written_in_ops.get(source as usize).copied().unwrap_or(true) {
                return;
            }
            if let Some(target) = canonical_scalar(source) {
                if target != source {
                    *r = target;
                }
            }
        };
        let mut state = ScalarReadState::new(ScalarReadMap::Custom(&mut visit));
        for op in &mut shader.ops {
            op.for_each_scalar_read_mut(&mut state);
        }
    }
    {
        let mut visit = |r: &mut u16| {
            let source = *r;
            if written_in_ops.get(source as usize).copied().unwrap_or(true)
                || written_in_setup
                    .get(source as usize)
                    .copied()
                    .unwrap_or(true)
            {
                return;
            }
            if let Some(target) = canonical_scalar(source) {
                if target != source {
                    *r = target;
                }
            }
        };
        let mut state = ScalarReadState::new(ScalarReadMap::Custom(&mut visit));
        for op in &mut shader.setup_ops {
            op.for_each_scalar_read_mut(&mut state);
        }
    }
    if !created.is_empty() {
        shader.const_inits.extend_from_slice(&created[..]);
        created.clear();
        shader.num_regs = shader.num_regs.max(fresh);
    }
}

/// The contiguous base holding `bits` as one tuple, appending fresh `const_inits` above `fresh`.
pub(super) fn pack_constant_tuple<S: BuildHasher>(
    bits: &[u32; 4],
    len: usize,
    fresh: &mut usize,
    created: &mut Vec<(u16, f32)>,
    packed: &mut HashMap<(usize, [u32; 4]), u16, S>,
) -> Option<u16> {
    let key = (len, *bits);
    if let Some(&base) = packed.get(&key) {
        return Some(base);
    }
    let end = fresh.checked_add(len)?;
    if end > u16::MAX as usize + 1 {
        return None;
    }
    let base = *fresh as u16;
    for (k, &value) in bits.iter().enumerate().take(len) {
        created.push((base.wrapping_add(k as u16), f32::from_bits(value)));
    }
    *fresh = end;
    packed.insert(key, base);
    Some(base)
}

/// Packs both arms of a run of `len` `Select`s starting at `start`, returning their bases. An arm
/// that already reads consecutive registers is kept as is.
pub(super) fn pack_select_arms(
    ops: &[Op],
    start: usize,
    len: usize,
    known: &RegMap<u32>,
    fresh: &mut usize,
    created: &mut Vec<(u16, f32)>,
    packed: &mut FxHashMap<(usize, [u32; 4]), u16>,
) -> Option<(u16, u16)> {
    let mut arms = [0u16; 2];
    for (side, arm) in arms.iter_mut().enumerate() {
        let mut lanes = [0u16; 4];
        for (k, lane) in lanes.iter_mut().enumerate().take(len) {
            let Op::Select { t, f, .. } = *ops.get(start + k)? else {
                return None;
            };
            *lane = if side == 0 { t } else { f };
        }
        if (0..len).all(|k| lanes[0].checked_add(k as u16) == Some(lanes[k])) {
            *arm = lanes[0];
            continue;
        }
        let mut bits = [0u32; 4];
        for (k, lane) in lanes.iter().enumerate().take(len) {
            bits[k] = known.get(*lane)?;
        }
        *arm = pack_constant_tuple(&bits, len, fresh, created, packed)?;
    }
    Some((arms[0], arms[1]))
}

/// Packs the constant `t` and `f` arms of adjacent `Select`s into contiguous canonical registers,
/// so `vectorize_runs` can coalesce them into one `VecSelect`. The longest packable prefix is
/// taken, so a later select with an unpackable arm does not block the rest.
#[inline(never)]
#[optimize(size)]
pub(super) fn pack_select_tuples(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 || !shader.ops.iter().any(|op| matches!(op, Op::Select { .. })) {
        return;
    }
    let n = shader.num_regs;
    let mut written_in_ops = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut written_in_ops, true);
    }
    let known = dense_reg_values(shader, &written_in_ops);
    if known.is_empty() {
        return;
    }
    let targets = collect_jump_targets(&shader.ops);
    let mut fresh = n;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut packed: FxHashMap<(usize, [u32; 4]), u16> = FxHashMap::default();
    let mut rewrites: Vec<(usize, usize, u16, u16)> = Vec::new();
    let mut i = 0;
    while i < shader.ops.len() {
        let Some(Op::Select { dst, cond, .. }) = shader.ops.get(i).copied() else {
            i += 1;
            continue;
        };
        let mut max_len = 1usize;
        while max_len < 4 && !targets[i + max_len] {
            match shader.ops.get(i + max_len).copied() {
                Some(Op::Select {
                    dst: d, cond: c, ..
                }) if c == cond && d == dst.wrapping_add(max_len as u16) => max_len += 1,
                _ => break,
            }
        }
        // A longer run can end on a select whose arms do not pack, so try the longest packable
        // prefix: the data lanes still fuse when a scalar merge follows them.
        let chosen = (2..=max_len).rev().find_map(|len| {
            let in_dst =
                u32::from(cond) >= u32::from(dst) && u32::from(cond) < u32::from(dst) + len as u32;
            if in_dst {
                return None;
            }
            let (t, f) = pack_select_arms(
                &shader.ops,
                i,
                len,
                &known,
                &mut fresh,
                &mut created,
                &mut packed,
            )?;
            Some((len, t, f))
        });
        match chosen {
            Some((len, t, f)) => {
                rewrites.push((i, len, t, f));
                i += len;
            }
            None => i += 1,
        }
    }
    for (index, len, t, f) in rewrites {
        for k in 0..len {
            if let Op::Select {
                t: slot, f: fslot, ..
            } = &mut shader.ops[index + k]
            {
                *slot = t.wrapping_add(k as u16);
                *fslot = f.wrapping_add(k as u16);
            }
        }
    }
    if !created.is_empty() {
        shader.const_inits.extend(created);
        shader.num_regs = shader.num_regs.max(fresh);
    }
}

/// Drops pure `setup_ops` whose every written register is unread by the draw-level ops.
#[inline(never)]
pub(super) fn eliminate_dead_setup_ops(shader: &mut CompiledShader, scratch: &mut Scratch) -> bool {
    if shader.setup_ops.is_empty() || shader.setup_ops.iter().any(|op| op.jump_target().is_some()) {
        return false;
    }
    let n = shader.num_regs;
    let live = &mut scratch.ok;
    live.clear();
    live.resize(n, false);
    for op in &shader.ops {
        mark_reads(op, &mut live[..], true);
    }
    let keep = &mut scratch.leader;
    keep.clear();
    keep.resize(shader.setup_ops.len(), true);
    let writes = &mut scratch.writes_buf;
    for i in (0..shader.setup_ops.len()).rev() {
        let op = shader.setup_ops[i];
        if op.is_root() {
            mark_reads(&op, &mut live[..], true);
            continue;
        }
        writes.clear();
        op.collect_writes(writes);
        let all_dead = !writes.is_empty()
            && writes
                .iter()
                .all(|&r| !live.get(r as usize).copied().unwrap_or(true));
        if all_dead {
            keep[i] = false;
            continue;
        }
        mark_writes(&op, &mut live[..], false);
        mark_reads(&op, &mut live[..], true);
    }
    if keep.iter().all(|&k| k) {
        return false;
    }
    let mut index = 0;
    shader.setup_ops.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
    true
}
