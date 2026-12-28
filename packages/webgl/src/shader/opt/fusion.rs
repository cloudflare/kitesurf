// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Algebraic fusion, store sinking, loop-invariant hoisting, and window fusions.

use super::*;

/// Fuses `Mul { dst: t, a, b }` into the single later `Add` that reads `t` in the same block,
/// provided nothing in between writes `a`, `b` or `t`.
#[inline(never)]
#[optimize(size)]
pub(super) fn fuse_mul_add(mut ops: Vec<Op>, use_count: &[u32], write_count: &[u32]) -> Vec<Op> {
    let mut has_mul = false;
    let mut has_add = false;
    for op in &ops {
        match op {
            Op::Mul { .. } => has_mul = true,
            Op::Add { .. } => has_add = true,
            _ => {}
        }
        if has_mul && has_add {
            break;
        }
    }
    if !has_mul || !has_add {
        return ops;
    }
    let blocks = block_ids(&ops);
    let mut keep = vec![true; ops.len()];
    for i in 0..ops.len() {
        let Op::Mul { dst: t, a, b } = ops[i] else {
            continue;
        };
        let once = |counts: &[u32]| counts.get(t as usize).copied() == Some(1);
        if !once(use_count) || !once(write_count) {
            continue;
        }
        let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
        for j in i + 1..stop {
            if blocks[j] != blocks[i] {
                break;
            }
            if let Op::Add { dst, a: aa, b: bb } = ops[j] {
                if aa == t || bb == t {
                    let c = if aa == t { bb } else { aa };
                    ops[j] = Op::MulAdd { dst, a, b, c };
                    keep[i] = false;
                    break;
                }
            }
            let reads_t = ops[j].reads_reg(t);
            let clobbers = ops[j].writes_reg(a) || ops[j].writes_reg(b) || ops[j].writes_reg(t);
            if reads_t || clobbers {
                break;
            }
        }
    }
    retain_ops(ops, &keep)
}

/// Computes a value at its store: for `Mov { dst: d, src: t }` (or `MaskedMov`) where `t` is
/// written once and read only by the store, the op writing `t` earlier in the same block moves
/// to the store and writes `d` directly (or becomes its masked form).
#[inline(never)]
#[optimize(size)]
pub(super) fn sink_into_stores(mut ops: Vec<Op>, num_regs: usize) -> Vec<Op> {
    if !ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. } | Op::MaskedMov { .. }))
    {
        return ops;
    }
    let reads = count_reads(&ops, num_regs);
    let writes = count_writes(&ops, num_regs);
    let blocks = block_ids(&ops);
    let mut keep = vec![true; ops.len()];
    let mut op_reads = Vec::new();
    for j in 0..ops.len() {
        let (d, t, masked) = match ops[j] {
            Op::Mov { dst, src } => (dst, src, false),
            Op::MaskedMov { dst, src } => (dst, src, true),
            _ => continue,
        };
        if reads.get(t as usize).copied() != Some(1) || writes.get(t as usize).copied() != Some(1) {
            continue;
        }
        let start = j.saturating_sub(MAX_LOCAL_SCAN);
        for i in (start..j).rev() {
            if blocks[i] != blocks[j] {
                break;
            }
            if !keep[i] {
                continue;
            }
            if !ops[i].writes_reg(t) {
                continue;
            }
            let sunk = if masked {
                ops[i].masked_into(d)
            } else {
                ops[i].retargeted(d)
            };
            let Some(sunk) = sunk else { break };
            let mut inputs_clobbered = false;
            op_reads.clear();
            ops[i].collect_reads(&mut op_reads);
            for &r in &op_reads {
                if ops[i + 1..j]
                    .iter()
                    .zip(&keep[i + 1..j])
                    .any(|(op, &k)| k && op.writes_reg(r))
                {
                    inputs_clobbered = true;
                    break;
                }
            }
            if !inputs_clobbered {
                ops[j] = sunk;
                keep[i] = false;
            }
            break;
        }
    }
    retain_ops(ops, &keep)
}

/// Moves pure ops that read only invariant registers out of the per-invocation loop, from any
/// position including loop bodies and masked blocks: such an op writes all lanes of a register
/// nothing else writes, so computing it once up front yields the value every execution would.
#[inline(never)]
#[optimize(size)]
pub(super) fn hoist_invariant_ops(
    ops: Vec<Op>,
    write_count: &[u32],
    invariant: &mut [bool],
) -> (Vec<Op>, Vec<Op>) {
    let mut hoisted = Vec::new();
    let mut kept: Vec<Op> = Vec::new();
    let mut remap: Vec<u32> = Vec::new();
    let mut copying = false;
    let mut writes = Vec::new();
    let mut reads = Vec::new();

    for (idx, &op) in ops.iter().enumerate() {
        let mut can_hoist = op.is_pure_hoistable();
        if can_hoist {
            writes.clear();
            op.collect_writes(&mut writes);
            if writes
                .iter()
                .any(|&r| write_count.get(r as usize).copied().unwrap_or(2) != 1)
            {
                can_hoist = false;
            }
            reads.clear();
            op.collect_reads(&mut reads);
            if reads
                .iter()
                .any(|&r| !invariant.get(r as usize).copied().unwrap_or(false))
            {
                can_hoist = false;
            }
        }

        if can_hoist {
            if !copying {
                copying = true;
                kept = Vec::with_capacity(ops.len());
                kept.extend_from_slice(&ops[..idx]);
                remap = Vec::with_capacity(ops.len() + 1);
                remap.extend(0..=idx as u32);
            } else {
                remap.push(kept.len() as u32);
            }
            op.mark_writes_into(invariant, true);
            hoisted.push(op);
        } else if copying {
            remap.push(kept.len() as u32);
            kept.push(op);
        }
    }
    if !copying {
        return (hoisted, ops);
    }
    remap.push(kept.len() as u32);
    remap_targets(&mut kept, &remap);
    (hoisted, kept)
}

pub(super) fn is_loop_invariant_op(op: &Op) -> bool {
    // Transcendentals skip inactive quads, whose old values may still be read later.
    let quad_masked = matches!(
        op,
        Op::Sin { .. }
            | Op::Cos { .. }
            | Op::SinCos { .. }
            | Op::Tan { .. }
            | Op::Asin { .. }
            | Op::Acos { .. }
            | Op::Atan { .. }
            | Op::Sinh { .. }
            | Op::Cosh { .. }
            | Op::Tanh { .. }
            | Op::Exp { .. }
            | Op::Exp2 { .. }
            | Op::Log { .. }
            | Op::Log2 { .. }
            | Op::Pow { .. }
            | Op::Atan2 { .. }
    );
    !quad_masked
        && (op.is_pure_hoistable()
            || matches!(
                op,
                Op::LoadInput { .. }
                    | Op::LoadBuiltin { .. }
                    | Op::VecMov { .. }
                    | Op::VecBin { .. }
                    | Op::VecBinS { .. }
                    | Op::VecUn { .. }
                    | Op::VecFmadd { .. }
                    | Op::VecFmaddS { .. }
                    | Op::VecFmsubS { .. }
                    | Op::VecSelect { .. }
            ))
}

/// Hoists only definitions that dominate their loop-local uses, including on zero-trip loops.
#[inline(never)]
#[optimize(size)]
pub(super) fn hoist_loop_invariants(shader: &mut CompiledShader) {
    let mut loops: Vec<(usize, usize)> = shader
        .ops
        .iter()
        .enumerate()
        .filter_map(|(end, op)| match *op {
            Op::LoopEnd { target } if (target as usize) < end => Some((target as usize, end)),
            _ => None,
        })
        .collect();
    // Hoisting is a heuristic: a shader with more loops than this would pay a whole-stream rescan
    // per loop, so its bodies keep their ops instead. That only loses optimization.
    if loops.is_empty() || loops.len() > MAX_HOIST_LOOPS {
        return;
    }
    crate::keyed_sort::sort_by_u64_key(&mut loops, |&(start, end)| (end - start) as u64);
    let mut structured = vec![true; loops.len()];
    let mut by_start: Vec<usize> = (0..loops.len()).collect();
    crate::keyed_sort::sort_by_u64_key(&mut by_start, |&i| {
        let (start, end) = loops[i];
        ((start as u64) << 32) | u64::from(u32::MAX - end as u32)
    });
    let mut open: Vec<usize> = Vec::with_capacity(loops.len());
    for idx in by_start {
        let (c, d) = loops[idx];
        while let Some(&top) = open.last() {
            let (a, b) = loops[top];
            if b < c {
                open.pop();
                continue;
            }
            if a < c && d < b {
                break;
            }
            structured[top] = false;
            structured[idx] = false;
            if b <= d {
                open.pop();
                continue;
            }
            break;
        }
        open.push(idx);
    }
    let n = shader.num_regs;
    let mut defs = count_writes(&shader.ops, n);
    for op in &shader.setup_ops {
        op.bump_writes_into(&mut defs);
    }
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        defs[r as usize] += 1;
    }
    let mut indexed = vec![false; n];
    for op in shader.setup_ops.iter().chain(&shader.ops) {
        if matches!(op, Op::LoadRegIndexed { .. } | Op::StoreRegIndexed { .. }) {
            op.mark_reads_into(&mut indexed, true);
            op.mark_writes_into(&mut indexed, true);
        }
    }
    // Reused per loop: `n` is the register count, so clearing costs the same as allocating.
    let mut written = vec![false; n];
    let mut outside = vec![false; n];
    let mut earlier_reads = vec![false; n];
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    let mut hoisted = Vec::new();
    let mut removed: Vec<usize> = Vec::new();

    for loop_index in 0..loops.len() {
        if !structured[loop_index] {
            continue;
        }
        let (start, end) = loops[loop_index];
        let ops = &shader.ops;
        written.fill(false);
        outside.copy_from_slice(&indexed);
        let mut bad_jump = false;
        for (i, op) in ops.iter().enumerate() {
            if let Some(target) = op.jump_target() {
                let target = target as usize;
                if !(start..=end).contains(&i) && target > start && target <= end {
                    bad_jump = true;
                }
            }
            if (start..=end).contains(&i) {
                op.mark_writes_into(&mut written, true);
                bad_jump |= matches!(op, Op::Jump { .. });
            } else {
                op.mark_reads_into(&mut outside, true);
            }
        }
        if bad_jump {
            continue;
        }
        earlier_reads.fill(false);
        for op in &shader.setup_ops {
            op.mark_reads_into(&mut outside, true);
        }

        hoisted.clear();
        removed.clear();
        // After a conditional transfer, a definition may not dominate its loop-local uses.
        let mut blocked = false;
        for (i, &op) in ops.iter().enumerate().take(end + 1).skip(start) {
            let header = matches!(op, Op::LoopPush { exit, .. } | Op::LoopLt { exit, .. }
                | Op::LoopLtAnd { exit, .. } if exit as usize == end + 1);
            let mut eligible = !blocked && is_loop_invariant_op(&op);
            writes.clear();
            op.collect_writes(&mut writes);
            for &r in &writes {
                let r = r as usize;
                eligible &= defs[r] == 1 && !outside[r] && !earlier_reads[r];
            }
            reads.clear();
            op.collect_reads(&mut reads);
            for &r in &reads {
                eligible &= !written[r as usize];
            }
            if eligible && !writes.is_empty() {
                for &r in &writes {
                    set_flag(&mut written, r, false);
                }
                hoisted.push(op);
                removed.push(i);
            }
            for &r in &reads {
                set_flag(&mut earlier_reads, r, true);
            }
            if !header && (op.is_control() || matches!(op, Op::Discard)) {
                blocked = true;
            }
        }
        if hoisted.is_empty() {
            continue;
        }
        let mut remove = vec![false; ops.len()];
        for &i in &removed {
            remove[i] = true;
        }

        let mut before = vec![0u32; ops.len() + 1];
        let mut out = Vec::with_capacity(ops.len());
        for (i, &op) in ops.iter().enumerate() {
            before[i] = out.len() as u32;
            if i == start {
                out.extend_from_slice(&hoisted);
            }
            if !remove[i] {
                out.push(op);
            }
        }
        before[ops.len()] = out.len() as u32;
        let mut inside = before.clone();
        // Back edges skip the preheader; entries from outside execute it.
        inside[start] += hoisted.len() as u32;
        let mut output_index = 0;
        for (i, _) in ops.iter().enumerate() {
            if i == start {
                output_index += hoisted.len();
            }
            if !remove[i] {
                out[output_index].remap_target(if (start..=end).contains(&i) {
                    &inside
                } else {
                    &before
                });
                output_index += 1;
            }
        }
        for (s, e) in loops.iter_mut().skip(loop_index + 1) {
            *s = before[*s] as usize;
            *e = before[*e] as usize;
        }
        shader.ops = out;
    }
}

/// Which fusion a `fuse_windows` pass applies to each candidate run.
#[derive(Clone, Copy)]
pub(super) enum WindowFuse<'a> {
    Pair(&'a [u32]),
    LoopLtAnd(&'a [u32]),
}

/// Replaces each run of `width` adjacent ops (with no jump into its middle) by one fused op.
#[inline(never)]
pub(super) fn fuse_windows(mut ops: Vec<Op>, width: usize, fuse: WindowFuse<'_>) -> Vec<Op> {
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
        let end = j + width;
        if end <= len && (!has_jumps || !targets[j + 1..end].contains(&true)) {
            let fused = match fuse {
                WindowFuse::Pair(use_count) => fuse_pair(ops[j], ops[j + 1], use_count),
                WindowFuse::LoopLtAnd(use_count) => {
                    fuse_loop_lt_and(ops[j], ops[j + 1], ops[j + 2], use_count)
                }
            };
            if let Some(fused) = fused {
                if has_jumps {
                    for slot in &mut remap[j + 1..end] {
                        *slot = out as u32;
                    }
                }
                ops[out] = fused;
                out += 1;
                j = end;
                continue;
            }
        }
        let op = ops[j];
        ops[out] = op;
        out += 1;
        j += 1;
    }
    ops.truncate(out);
    if has_jumps {
        remap[len] = out as u32;
        remap_targets(&mut ops, &remap);
    }
    ops
}

/// Fuses `if` bodies that end by clearing a flag with the gate after them.
/// - `if (c) <clear flag>;` keeps the gate: `MaskPush { cond, skip: pop }`, `MaskedMov { dst:
///   flag, src: 0 }`, `MaskPop`, then `MaskPush { cond: flag, skip }` becomes `ExitIf`.
/// - Any other body turns the same `MaskedMov`, `MaskPop` and `MaskPush` into `EndIfExit`.
#[inline(never)]
pub(super) fn fuse_exits(ops: Vec<Op>, is_zero: &[bool]) -> Vec<Op> {
    if !ops.iter().any(|op| matches!(op, Op::MaskPush { .. })) {
        return ops;
    }
    let mut jumps_to = vec![0u32; ops.len() + 1];
    let mut only_empty_skips_to = vec![true; ops.len() + 1];
    for op in &ops {
        if let Some(t) = op.jump_target() {
            let slot = t as usize;
            if let Some(count) = jumps_to.get_mut(slot) {
                *count += 1;
            }
            let skips_when_empty = matches!(
                op,
                Op::MaskPush { .. }
                    | Op::IfCmp { .. }
                    | Op::MaskElse { .. }
                    | Op::ExitIf { .. }
                    | Op::ExitIfCmp { .. }
                    | Op::EndIfExit { .. }
            );
            if let Some(flag) = only_empty_skips_to.get_mut(slot) {
                *flag &= skips_when_empty;
            }
        }
    }
    let zero = |r: u16| is_zero.get(r as usize).copied().unwrap_or(false);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut j = 0;
    while j < ops.len() {
        remap[j] = out.len() as u32;
        if let Some(
            &[Op::MaskPush { cond, skip: pop }, Op::MaskedMov { dst: flag, src }, Op::MaskPop, Op::MaskPush { cond: gate, skip }],
        ) = ops.get(j..j + 4)
        {
            let inside_ok = jumps_to[j + 1] == 0 && jumps_to[j + 2] == 1 && jumps_to[j + 3] == 0;
            if pop as usize == j + 2 && gate == flag && zero(src) && inside_ok {
                for slot in &mut remap[j + 1..j + 4] {
                    *slot = out.len() as u32;
                }
                out.push(Op::ExitIf { cond, flag, skip });
                j += 4;
                continue;
            }
        }
        if let Some(
            &[Op::MaskedMov { dst: flag, src }, Op::MaskPop, Op::MaskPush { cond: gate, skip }],
        ) = ops.get(j..j + 3)
        {
            if gate == flag && zero(src) && only_empty_skips_to[j + 1] && jumps_to[j + 2] == 0 {
                for slot in &mut remap[j + 1..j + 3] {
                    *slot = out.len() as u32;
                }
                out.push(Op::EndIfExit { flag, skip });
                j += 3;
                continue;
            }
        }
        out.push(ops[j]);
        j += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Fuses a `Ge`/`Le` and the `And` with the constant `1.0` that consumes its mask into
/// `Op::Step`, the GLSL `step(edge, x)` as one op. The clustering pass groups the comparisons
/// and the `And`s apart, so the pair is matched by dataflow inside one straight-line block.
#[inline(never)]
#[optimize(size)]
pub(super) fn fuse_steps(ops: Vec<Op>, consts: &RegMap<u32>) -> Vec<Op> {
    // `step` is the `And` with `1.0` that masks a comparison; without one there is no pair.
    if !ops.iter().any(|op| matches!(op, Op::And { .. })) {
        return ops;
    }
    let n = ops.len();
    let reads = count_reads(&ops, max_reg(&ops) + 1);
    let blocks = block_ids(&ops);
    let one_bits = 1.0f32.to_bits();
    let mut rewrite: Vec<Option<Op>> = vec![None; n];
    let mut deleted = vec![false; n];
    for (i, op) in ops.iter().enumerate() {
        let Op::And { dst, a, b } = *op else { continue };
        let mask = if consts.get(a) == Some(one_bits) {
            b
        } else if consts.get(b) == Some(one_bits) {
            a
        } else {
            continue;
        };
        // A second reader of the mask would lose the `0.0` lanes the `And` produced.
        if reads.get(mask as usize).copied().unwrap_or(0) != 1 {
            continue;
        }
        let mut def = None;
        let start = i.saturating_sub(MAX_LOCAL_SCAN);
        for j in (start..i).rev() {
            if blocks[j] != blocks[i] {
                break;
            }
            if ops[j].writes_reg(mask) {
                def = Some(j);
                break;
            }
        }
        let Some(j) = def else { continue };
        let (edge, x) = match ops[j] {
            Op::Ge {
                dst: d,
                a: x,
                b: edge,
            } if d == mask => (edge, x),
            Op::Le {
                dst: d,
                a: edge,
                b: x,
            } if d == mask => (edge, x),
            _ => continue,
        };
        // The fused op writes `dst` where the comparison sat, so nothing between may touch it.
        if ops[j + 1..i]
            .iter()
            .any(|op| op.reads_reg(dst) || op.writes_reg(dst))
        {
            continue;
        }
        rewrite[j] = Some(Op::Step { dst, edge, x });
        deleted[i] = true;
    }
    let mut out = Vec::with_capacity(n);
    for (i, &op) in ops.iter().enumerate() {
        out.push(rewrite[i].unwrap_or(op));
    }
    if deleted.iter().any(|&d| d) {
        // Deleting an op shifts every later index, including jump targets.
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        return retain_ops(out, &keep);
    }
    out
}

pub(super) fn cmp_parts(op: Op) -> Option<(CmpOp, u16, u16, u16)> {
    match op {
        Op::Lt { dst, a, b } => Some((CmpOp::Lt, dst, a, b)),
        Op::Le { dst, a, b } => Some((CmpOp::Le, dst, a, b)),
        Op::Gt { dst, a, b } => Some((CmpOp::Gt, dst, a, b)),
        Op::Ge { dst, a, b } => Some((CmpOp::Ge, dst, a, b)),
        Op::Eq { dst, a, b } => Some((CmpOp::Eq, dst, a, b)),
        Op::Ne { dst, a, b } => Some((CmpOp::Ne, dst, a, b)),
        _ => None,
    }
}

pub(super) fn fuse_pair(first: Op, second: Op, use_count: &[u32]) -> Option<Op> {
    let single_use = |r: u16| use_count.get(r as usize).copied().unwrap_or(2) == 1;
    match second {
        Op::LoopPush { cond: t, exit } if single_use(t) => match first {
            Op::Lt { dst, a, b } if dst == t => Some(Op::LoopLt { a, b, exit }),
            _ => None,
        },
        Op::MaskPush { cond: t, skip } if single_use(t) => cmp_parts(first)
            .filter(|&(_, dst, _, _)| dst == t)
            .map(|(op, _, a, b)| Op::IfCmp { op, a, b, skip }),
        Op::ExitIf {
            cond: t,
            flag,
            skip,
        } if single_use(t) => {
            cmp_parts(first)
                .filter(|&(_, dst, _, _)| dst == t)
                .map(|(op, _, a, b)| Op::ExitIfCmp {
                    op,
                    a,
                    b,
                    flag,
                    skip,
                })
        }
        Op::MaskedMov { dst, src: t } if single_use(t) => match first {
            Op::Add { dst: d0, a, b } if d0 == t => Some(Op::MaskedAdd { dst, a, b }),
            Op::Sub { dst: d0, a, b } if d0 == t => Some(Op::MaskedSub { dst, a, b }),
            Op::Mul { dst: d0, a, b } if d0 == t => Some(Op::MaskedMul { dst, a, b }),
            Op::MulAdd { dst: d0, a, b, c } if d0 == t => Some(Op::MaskedMulAdd { dst, a, b, c }),
            _ => None,
        },
        Op::Min { dst, a, b } => match first {
            Op::Max {
                dst: d0,
                a: x,
                b: lo,
            } if d0 == a && single_use(d0) => Some(Op::Clamp { dst, x, lo, hi: b }),
            Op::Max {
                dst: d0,
                a: x,
                b: lo,
            } if d0 == b && single_use(d0) => Some(Op::Clamp { dst, x, lo, hi: a }),
            _ => None,
        },
        // The second op must still read the input the first op read, so the first may not
        // overwrite it, and the two results must land in different registers.
        Op::Cos { dst: dc, src: s1 } => match first {
            Op::Sin { dst: ds, src: s0 } if s0 == s1 && ds != s0 && ds != dc => Some(Op::SinCos {
                dst_sin: ds,
                dst_cos: dc,
                src: s0,
            }),
            _ => None,
        },
        Op::Sin { dst: ds, src: s1 } => match first {
            Op::Cos { dst: dc, src: s0 } if s0 == s1 && dc != s0 && ds != dc => Some(Op::SinCos {
                dst_sin: ds,
                dst_cos: dc,
                src: s0,
            }),
            _ => None,
        },
        _ => None,
    }
}

/// Fuses a `Sin` and a `Cos` of one source anywhere in the same straight-line block, moving the
/// `SinCos` to the first occurrence. The source must survive to the second op and the second
/// destination must not be touched in between, so both results are valid before their uses.
#[inline(never)]
#[optimize(size)]
pub(super) fn fuse_sincos(mut ops: Vec<Op>) -> Vec<Op> {
    // A fused pair needs one `Sin` and one `Cos` of the same source; without both, none exists.
    if !ops.iter().any(|op| matches!(op, Op::Sin { .. }))
        || !ops.iter().any(|op| matches!(op, Op::Cos { .. }))
    {
        return ops;
    }
    let blocks = block_ids(&ops);
    let mut deleted = vec![false; ops.len()];
    for i in 0..ops.len() {
        if deleted[i] {
            continue;
        }
        let (first, src) = match ops[i] {
            Op::Sin { dst, src } => (dst, src),
            Op::Cos { dst, src } => (dst, src),
            _ => continue,
        };
        if first == src {
            continue;
        }
        let stop = (i + 1 + MAX_LOCAL_SCAN).min(ops.len());
        for j in i + 1..stop {
            if blocks[j] != blocks[i] {
                break;
            }
            let partner = match (ops[i], ops[j]) {
                (Op::Sin { .. }, Op::Cos { dst, src: s }) if s == src => dst,
                (Op::Cos { .. }, Op::Sin { dst, src: s }) if s == src => dst,
                _ => continue,
            };
            let mut ok = partner != src && partner != first;
            for op in &ops[i + 1..j] {
                ok &= !op.reads_reg(partner);
                ok &= !op.writes_reg(src) && !op.writes_reg(partner);
            }
            if !ok {
                continue;
            }
            let (dst_sin, dst_cos) = match ops[i] {
                Op::Sin { dst, .. } => (dst, partner),
                Op::Cos { dst, .. } => (partner, dst),
                _ => unreachable!("matched a Sin or Cos above"),
            };
            ops[i] = Op::SinCos {
                dst_sin,
                dst_cos,
                src,
            };
            deleted[j] = true;
            break;
        }
    }
    if deleted.iter().any(|&d| d) {
        let keep: Vec<bool> = deleted.iter().map(|&d| !d).collect();
        return retain_ops(ops, &keep);
    }
    ops
}

pub(super) fn fuse_loop_lt_and(o0: Op, o1: Op, o2: Op, use_count: &[u32]) -> Option<Op> {
    let single_use = |r: u16| use_count.get(r as usize).copied().unwrap_or(2) == 1;
    match (o0, o1, o2) {
        (Op::Lt { dst: t, a, b }, Op::And { dst: u, a: x, b: y }, Op::LoopPush { cond, exit })
            if cond == u && single_use(t) && single_use(u) && (x == t) != (y == t) =>
        {
            let flag = if x == t { y } else { x };
            Some(Op::LoopLtAnd { a, b, flag, exit })
        }
        _ => None,
    }
}

pub(super) fn bin_parts(op: Op) -> Option<(VecBinOp, u16, u16, u16)> {
    match op {
        Op::Add { dst, a, b } => Some((VecBinOp::Add, dst, a, b)),
        Op::Sub { dst, a, b } => Some((VecBinOp::Sub, dst, a, b)),
        Op::Mul { dst, a, b } => Some((VecBinOp::Mul, dst, a, b)),
        Op::Div { dst, a, b } => Some((VecBinOp::Div, dst, a, b)),
        Op::Min { dst, a, b } => Some((VecBinOp::Min, dst, a, b)),
        Op::Max { dst, a, b } => Some((VecBinOp::Max, dst, a, b)),
        Op::Step { dst, edge, x } => Some((VecBinOp::Step, dst, edge, x)),
        _ => None,
    }
}

pub(super) fn un_parts(op: Op) -> Option<(VecUnOp, u16, u16)> {
    match op {
        Op::Neg { dst, src } => Some((VecUnOp::Neg, dst, src)),
        Op::Abs { dst, src } => Some((VecUnOp::Abs, dst, src)),
        Op::Sqrt { dst, src } => Some((VecUnOp::Sqrt, dst, src)),
        Op::Floor { dst, src } => Some((VecUnOp::Floor, dst, src)),
        Op::Fract { dst, src } => Some((VecUnOp::Fract, dst, src)),
        Op::Exp { dst, src } => Some((VecUnOp::Exp, dst, src)),
        Op::Exp2 { dst, src } => Some((VecUnOp::Exp2, dst, src)),
        Op::Sin { dst, src } => Some((VecUnOp::Sin, dst, src)),
        Op::Cos { dst, src } => Some((VecUnOp::Cos, dst, src)),
        _ => None,
    }
}
