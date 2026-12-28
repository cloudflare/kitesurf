// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Mix/clamp, smoothstep, and broadcast-vector algebraic fusion plus dead-temp proofs.

use super::*;

/// True when scalar `r` is one of `base..base + count`.
#[inline(always)]
pub(super) fn in_span_range(r: u16, base: u16, count: u8) -> bool {
    r >= base && u32::from(r) < u32::from(base) + u32::from(count)
}

/// True when writing `dst..dst + count` would clobber a source range before it is fully read.
/// An exact in-place `dst == src` stays safe: both loops read and write lane `k` in lockstep.
#[inline(always)]
pub(super) fn dst_clobbers_src(dst: u16, src: u16, count: u8) -> bool {
    dst != src && ranges_overlap(dst, src, u16::from(count))
}

/// True when every register in `base..base + count` is read exactly once in the program.
#[inline(always)]
pub(super) fn single_use(reads: &[u32], base: u16, count: u8) -> bool {
    (0..u16::from(count)).all(|k| reads.get(usize::from(base) + usize::from(k)) == Some(&1))
}

/// True when `base..base + count` is dead after `from` in its straight-line block: no read of a
/// still-live lane occurs before an all-lanes write kills it, and control flow ends the scan
/// before every lane is killed. Register reuse after allocation leaves global read counts high,
/// so a shared temp needs this local proof instead.
pub(super) fn temp_dead_after(
    ops: &[Op],
    targets: &[bool],
    base: u16,
    count: u8,
    from: usize,
) -> bool {
    temp_dead_after_mask(ops, targets, base, count, from, 0)
}

/// True when no path after `from` reads a live lane of `base..base + count` before an
/// all-lanes write kills it. Unlike `temp_dead_after_mask`, this follows control-flow edges and
/// loops, so a temp reused in a later block still proves dead.
#[optimize(size)]
pub(super) fn temp_dead_after_control(
    ops: &[Op],
    base: u16,
    count: u8,
    from: usize,
    dead: u32,
) -> bool {
    let n = u16::from(count);
    if n == 0 {
        return true;
    }
    let full = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    if dead & full == full {
        return true;
    }
    let lo = u32::from(base);
    let hi = lo + u32::from(n);
    let states = 1usize << n;
    let mut seen = vec![false; ops.len() * states];
    let mut stack = vec![(from + 1, dead & full)];
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    while let Some((pc, dead)) = stack.pop() {
        if dead == full || pc >= ops.len() {
            continue;
        }
        let slot = pc * states + dead as usize;
        if seen[slot] {
            continue;
        }
        seen[slot] = true;
        let op = &ops[pc];
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let r32 = u32::from(r);
            if r32 >= lo && r32 < hi && dead & (1 << (r32 - lo)) == 0 {
                return false;
            }
        }
        let mut next_dead = dead;
        if op.writes_all_lanes() {
            writes.clear();
            op.collect_writes(&mut writes);
            for &r in &writes {
                let r32 = u32::from(r);
                if r32 >= lo && r32 < hi {
                    next_dead |= 1 << (r32 - lo);
                }
            }
        }
        if next_dead == full {
            continue;
        }
        match *op {
            Op::Jump { target } | Op::LoopEnd { target } => {
                stack.push((target as usize, next_dead));
            }
            _ => {
                if let Some(target) = op.jump_target() {
                    stack.push((target as usize, next_dead));
                }
                if pc + 1 < ops.len() {
                    stack.push((pc + 1, next_dead));
                }
            }
        }
    }
    true
}

pub(super) fn temp_dead_after_mask(
    ops: &[Op],
    targets: &[bool],
    base: u16,
    count: u8,
    from: usize,
    mut dead: u32,
) -> bool {
    let n = u16::from(count);
    if n == 0 {
        return true;
    }
    let full = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
    if dead & full == full {
        return true;
    }
    let stop = (from + 1 + MAX_LOCAL_SCAN).min(ops.len());
    let len = u32::from(n);
    for k in from + 1..stop {
        if targets.get(k).copied().unwrap_or(false) {
            return false;
        }
        let op = &ops[k];
        if op.reads_in_range(base, len) {
            for lane in 0..n {
                if dead & (1 << lane) == 0 && op.reads_reg(base.wrapping_add(lane)) {
                    return false;
                }
            }
        }
        if op.is_control() || matches!(op, Op::Discard) {
            let terminal = matches!(op, Op::ReturnVec4 { .. } | Op::Discard);
            return terminal && k + 1 == ops.len();
        }
        if op.writes_all_lanes() && op.writes_in_range(base, len) {
            for lane in 0..n {
                if op.writes_reg(base.wrapping_add(lane)) {
                    dead |= 1 << lane;
                }
            }
        }
        if dead == full {
            return true;
        }
    }
    stop == ops.len()
}

/// Fuses the two-op `mix`/`clamp` lowerings into one `VecMixS`/`VecClampS`. Both are bit-identical
/// to the pair and drop a `regs[tmp]` round-trip. A clobbered temp, a partially overlapping
/// destination, or a jump into the pair fails.
#[cfg(test)]
pub(super) fn fuse_mix_pair(first: Op, second: Op, reads: &[u32]) -> Option<Op> {
    fuse_mix_pair_impl(first, second, reads, None)
}

pub(super) fn fuse_mix_pair_impl(
    first: Op,
    second: Op,
    reads: &[u32],
    local_dead: Option<(&[Op], &[bool], usize)>,
) -> Option<Op> {
    let temp_unused = |tmp: u16, count: u8| {
        if single_use(reads, tmp, count) {
            return true;
        }
        let n = u16::from(count);
        let mut dead = 0u32;
        for lane in 0..n {
            if reads.get(usize::from(tmp) + usize::from(lane)) == Some(&1) {
                dead |= 1 << lane;
            }
        }
        local_dead.is_some_and(|(ops, targets, second_index)| {
            temp_dead_after_mask(ops, targets, tmp, count, second_index, dead)
                || temp_dead_after_control(ops, tmp, count, second_index, dead)
        })
    };
    match (first, second) {
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count,
                dst: tmp,
                a: b_src,
                b: a_src,
            },
            Op::VecFmaddS {
                count: n,
                dst,
                a: ta,
                s: t,
                c,
            },
        ) if count == n && ta == tmp && c == a_src => {
            if ranges_overlap(tmp, a_src, u16::from(count))
                || ranges_overlap(tmp, b_src, u16::from(count))
                || in_span_range(t, tmp, count)
                || !temp_unused(tmp, count)
                || dst_clobbers_src(dst, a_src, count)
                || dst_clobbers_src(dst, b_src, count)
                || in_span_range(t, dst, count)
            {
                return None;
            }
            Some(Op::VecMixS {
                dst,
                a: a_src,
                b: b_src,
                t,
                count,
            })
        }
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count,
                dst: tmp,
                a: src,
                s: lo,
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: n,
                dst,
                a: ta,
                s: hi,
            },
        ) if count == n && ta == tmp => {
            if ranges_overlap(tmp, src, u16::from(count))
                || in_span_range(lo, tmp, count)
                || in_span_range(hi, tmp, count)
                || !temp_unused(tmp, count)
                || (dst > src && ranges_overlap(dst, src, u16::from(count)))
                || in_span_range(lo, dst, count)
                || in_span_range(hi, dst, count)
            {
                return None;
            }
            Some(Op::VecClampS {
                dst,
                src,
                lo,
                hi,
                count,
            })
        }
        _ => None,
    }
}

/// True when an adjacent pair has the shape `fuse_mix_pair_impl` can fuse, before overlap and
/// liveness checks.
#[inline]
pub(super) fn is_mix_clamp_pair(first: Op, second: Op) -> bool {
    match (first, second) {
        (
            Op::VecBin {
                op: VecBinOp::Sub,
                count,
                dst: tmp,
                b: a_src,
                ..
            },
            Op::VecFmaddS {
                count: n, a: ta, c, ..
            },
        ) => count == n && ta == tmp && c == a_src,
        (
            Op::VecBinS {
                op: VecBinOp::Max,
                count,
                dst: tmp,
                ..
            },
            Op::VecBinS {
                op: VecBinOp::Min,
                count: n,
                a: ta,
                ..
            },
        ) => count == n && ta == tmp,
        _ => false,
    }
}

/// Rewrites adjacent `VecBin::Sub`+`VecFmaddS` and `VecBinS::Max`+`VecBinS::Min` pairs. Returns
/// `None` when no pair fuses, so a shader without candidates keeps its op vector untouched.
#[inline(never)]
#[optimize(size)]
pub(super) fn fuse_mix_clamp(
    ops: &[Op],
    num_regs: usize,
    scratch: &mut Scratch,
) -> Option<Vec<Op>> {
    if ops.len() < 2 || !ops.windows(2).any(|w| is_mix_clamp_pair(w[0], w[1])) {
        return None;
    }
    fill_jump_targets(ops, &mut scratch.targets);
    fill_read_counts(ops, num_regs, &mut scratch.reads);
    let mut remap = std::mem::take(&mut scratch.remap);
    remap.clear();
    let targets = &scratch.targets;
    let reads = &scratch.reads;
    // The rewrite copies lazily: the first fusion seeds `out` with the untouched prefix, so a
    // shader whose candidates never pair up pays no copy at all.
    let mut out: Vec<Op> = Vec::new();
    let mut copying = false;
    let mut i = 0;
    while i < ops.len() {
        if i + 1 < ops.len() && !targets[i + 1] && is_mix_clamp_pair(ops[i], ops[i + 1]) {
            if let Some(fused) =
                fuse_mix_pair_impl(ops[i], ops[i + 1], reads, Some((ops, targets, i + 1)))
            {
                if !copying {
                    copying = true;
                    out = Vec::with_capacity(ops.len());
                    out.extend_from_slice(&ops[..i]);
                    remap.extend(0..i as u32);
                }
                remap.push(out.len() as u32);
                remap.push(out.len() as u32);
                out.push(fused);
                i += 2;
                continue;
            }
        }
        if copying {
            remap.push(out.len() as u32);
            out.push(ops[i]);
        }
        i += 1;
    }
    if !copying {
        scratch.remap = remap;
        return None;
    }
    remap.push(out.len() as u32);
    remap_targets(&mut out, &remap);
    scratch.remap = remap;
    Some(out)
}

/// Constant bit pattern of `r` when no op in the stream writes it.
pub(super) fn const_bits_of(const_inits: &[(u16, f32)], written: &[bool], r: u16) -> Option<u32> {
    if written.get(r as usize).copied().unwrap_or(true) {
        return None;
    }
    const_inits
        .iter()
        .find(|&&(cr, _)| cr == r)
        .map(|&(_, v)| v.to_bits())
}

/// Matches the `smoothstep` lowering after `reduce_uniform_divs` folded its division into a
/// reciprocal multiply, either as the seven scalar ops or the six-op form whose two `t` products
/// vectorized into one `VecBinS`, and returns the single fused op with bit-identical arithmetic.
pub(super) fn match_smoothstep(
    ops: &[Op],
    targets: &[bool],
    written: &[bool],
    const_inits: &[(u16, f32)],
    i: usize,
) -> Option<(Op, usize)> {
    if i + 6 > ops.len() {
        return None;
    }
    let (d0, x, e0) = match ops[i] {
        Op::Sub { dst, a, b } => (dst, a, b),
        _ => return None,
    };
    let latest = |dsts: &[u16], r: u16| dsts.iter().rposition(|&d| d == r);
    let mut dsts = [0u16; 6];
    dsts[0] = d0;
    let (d1, inv) = match ops[i + 1] {
        Op::Mul { dst, a, b } => {
            let other = if a == d0 {
                b
            } else if b == d0 {
                a
            } else {
                return None;
            };
            (dst, other)
        }
        _ => return None,
    };
    if latest(&dsts[..1], inv).is_some() {
        return None;
    }
    dsts[1] = d1;
    let (d2, lo, hi) = match ops[i + 2] {
        Op::Clamp { dst, x: cx, lo, hi } if cx == d1 => (dst, lo, hi),
        _ => return None,
    };
    if latest(&dsts[..2], lo).is_some() || latest(&dsts[..2], hi).is_some() {
        return None;
    }
    dsts[2] = d2;
    let (out, len, three) = if matches!(
        ops[i + 3],
        Op::VecBinS {
            op: VecBinOp::Mul,
            count: 2,
            ..
        }
    ) {
        if i + 5 >= ops.len() {
            return None;
        }
        let (d3, d4, two) = match ops[i + 3] {
            Op::VecBinS {
                op: VecBinOp::Mul,
                count: 2,
                dst,
                a,
                s,
            } if a == d2 && s == d2 && latest(&dsts[..3], d2) == Some(2) => {
                let two = d2.checked_add(1)?;
                let d4 = dst.checked_add(1)?;
                if latest(&dsts[..3], two).is_some() || ranges_overlap(dst, d2, 2) {
                    return None;
                }
                (dst, d4, two)
            }
            _ => return None,
        };
        dsts[3] = d3;
        dsts[4] = d4;
        let (d5, three) = match ops[i + 4] {
            Op::Sub { dst, a, b } if b == d4 => (dst, a),
            _ => return None,
        };
        if latest(&dsts[..5], d4) != Some(4) || latest(&dsts[..5], three).is_some() {
            return None;
        }
        dsts[5] = d5;
        let out = match ops[i + 5] {
            Op::Mul { dst, a, b } => {
                let roles = (latest(&dsts[..6], a), latest(&dsts[..6], b));
                if roles == (Some(3), Some(5)) || roles == (Some(5), Some(3)) {
                    dst
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if const_bits_of(const_inits, written, two)? != 2.0f32.to_bits()
            || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
        {
            return None;
        }
        (out, 6usize, three)
    } else {
        if i + 6 >= ops.len() {
            return None;
        }
        let d3 = match ops[i + 3] {
            Op::Mul { dst, a, b } if a == d2 && b == d2 => dst,
            _ => return None,
        };
        dsts[3] = d3;
        let (d4, two) = match ops[i + 4] {
            Op::Mul { dst, a, b } => {
                let other = if a == d2 {
                    b
                } else if b == d2 {
                    a
                } else {
                    return None;
                };
                (dst, other)
            }
            _ => return None,
        };
        if latest(&dsts[..4], d2) != Some(2) || latest(&dsts[..4], two).is_some() {
            return None;
        }
        dsts[4] = d4;
        let (d5, three) = match ops[i + 5] {
            Op::Sub { dst, a, b } if b == d4 => (dst, a),
            _ => return None,
        };
        if latest(&dsts[..5], d4) != Some(4) || latest(&dsts[..5], three).is_some() {
            return None;
        }
        dsts[5] = d5;
        let out = match ops[i + 6] {
            Op::Mul { dst, a, b } => {
                let roles = (latest(&dsts[..6], a), latest(&dsts[..6], b));
                if roles == (Some(3), Some(5)) || roles == (Some(5), Some(3)) {
                    dst
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if const_bits_of(const_inits, written, two)? != 2.0f32.to_bits()
            || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
        {
            return None;
        }
        (out, 7usize, three)
    };
    if (i + 1..i + len).any(|k| targets.get(k).copied().unwrap_or(false)) {
        return None;
    }
    if const_bits_of(const_inits, written, lo)? != 0.0f32.to_bits()
        || const_bits_of(const_inits, written, hi)? != 1.0f32.to_bits()
        || const_bits_of(const_inits, written, three)? != 3.0f32.to_bits()
    {
        return None;
    }
    for k in 0..6 {
        let r = dsts[k];
        if r == out || dsts[..k].contains(&r) {
            continue;
        }
        if !temp_dead_after(ops, targets, r, 1, i + len - 1) {
            return None;
        }
    }
    Some((
        Op::Smoothstep {
            dst: out,
            x,
            e0,
            e1: inv,
            count: 1,
            flags: 0b1111,
        },
        len,
    ))
}

/// True when `ops` holds a 6-op vector or 7-op scalar `smoothstep` lowering, both centered on a
/// `Sub`/`Mul`/`Clamp` prefix. One scan gates the whole pass before it builds any index.
#[inline]
pub(super) fn has_smoothstep_candidate(ops: &[Op]) -> bool {
    let mut i = 2usize;
    while i < ops.len() {
        if matches!(ops[i], Op::Clamp { .. })
            && matches!(ops[i - 1], Op::Mul { .. })
            && matches!(ops[i - 2], Op::Sub { .. })
        {
            let vector = i + 3 < ops.len()
                && matches!(
                    ops[i + 1],
                    Op::VecBinS {
                        op: VecBinOp::Mul,
                        count: 2,
                        ..
                    }
                )
                && matches!(ops[i + 2], Op::Sub { .. })
                && matches!(ops[i + 3], Op::Mul { .. });
            let scalar = i + 4 < ops.len()
                && matches!(ops[i + 1], Op::Mul { .. })
                && matches!(ops[i + 2], Op::Mul { .. })
                && matches!(ops[i + 3], Op::Sub { .. })
                && matches!(ops[i + 4], Op::Mul { .. });
            if vector || scalar {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Fuses the scalar `smoothstep` lowering sequence into one `Smoothstep` op.
#[inline(never)]
pub(super) fn fuse_smoothstep(shader: &mut CompiledShader, scratch: &mut Scratch) {
    if !has_smoothstep_candidate(&shader.ops) {
        return;
    }
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    scratch.written.clear();
    scratch.written.resize(shader.num_regs, false);
    for op in &shader.ops {
        mark_writes(op, &mut scratch.written, true);
    }
    let mut ops = std::mem::take(&mut shader.ops);
    let mut keep: Vec<bool> = Vec::new();
    let mut changed = false;
    let mut i = 0;
    while i < ops.len() {
        let matched = match_smoothstep(
            &ops,
            &scratch.targets,
            &scratch.written,
            &shader.const_inits,
            i,
        );
        if let Some((fused, len)) = matched {
            if keep.is_empty() {
                keep = vec![true; ops.len()];
            }
            ops[i] = fused;
            for k in 1..len {
                keep[i + k] = false;
            }
            changed = true;
            i += len;
        } else {
            i += 1;
        }
    }
    shader.ops = if changed { retain_ops(ops, &keep) } else { ops };
}

/// The `VecBinS` opcode matching a `VecBin` whose operand is a broadcast scalar register.
pub(super) fn broadcast_scalar_op(op: VecBinOp, broadcast_is_b: bool) -> Option<VecBinOp> {
    use VecBinOp::*;
    if broadcast_is_b {
        return Some(op);
    }
    match op {
        Add | Mul => Some(op),
        Sub => Some(SubR),
        Div => Some(DivR),
        Step => Some(StepR),
        StepR => Some(Step),
        SubR => Some(Sub),
        DivR => Some(Div),
        Min | Max => None,
    }
}

/// First `Mov` splat run that structurally folds into a following `VecBin`.
pub(super) fn find_broadcast_vec_bin(ops: &[Op]) -> Option<usize> {
    let mut i = 0usize;
    while i < ops.len() {
        if broadcast_vec_bin_at(ops, i).is_some() {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Returns `(splat_lanes, scalar_src, vec_idx)` when `ops[i..]` is a `Mov` splat chain that
/// structurally folds into its `VecBin`.
pub(super) fn broadcast_vec_bin_at(ops: &[Op], i: usize) -> Option<(usize, u16, usize)> {
    let src = match ops[i] {
        Op::Mov { dst, src } if dst == src.wrapping_add(1) => src,
        _ => return None,
    };
    let mut k = 1usize;
    while k < 3 && i + k < ops.len() {
        match ops[i + k] {
            Op::Mov { dst, src: s2 } if s2 == src && dst == src.wrapping_add(1 + k as u16) => {
                k += 1;
            }
            _ => break,
        }
    }
    let vec_idx = i + k;
    let Op::VecBin {
        op, count, a, b, ..
    } = *ops.get(vec_idx)?
    else {
        return None;
    };
    let n = u16::from(count);
    let target_is_b = b == src;
    let target_is_a = a == src;
    if n == k as u16 + 1
        && (2..=4).contains(&n)
        && (target_is_b || target_is_a)
        && src.checked_add(n).is_some()
        && broadcast_scalar_op(op, target_is_b).is_some()
    {
        Some((k, src, vec_idx))
    } else {
        None
    }
}

/// Folds `Mov` lane splats feeding a `VecBin` into one `VecBinS` with the splatted scalar.
#[inline(never)]
pub(super) fn fold_broadcast_vec_bins(shader: &mut CompiledShader, scratch: &mut Scratch) {
    let Some(first) = find_broadcast_vec_bin(&shader.ops) else {
        return;
    };
    fill_jump_targets(&shader.ops, &mut scratch.targets);
    let mut ops = std::mem::take(&mut shader.ops);
    let mut keep: Vec<bool> = Vec::new();
    let mut changed = false;
    let mut i = first;
    while i < ops.len() {
        let Some((k, src, vec_idx)) = broadcast_vec_bin_at(&ops, i) else {
            i += 1;
            continue;
        };
        let Op::VecBin {
            op,
            count,
            dst,
            a,
            b,
        } = ops[vec_idx]
        else {
            i += 1;
            continue;
        };
        let target_is_b = b == src;
        let other = if target_is_b { a } else { b };
        let removed_base = src.wrapping_add(1);
        let removed_count = k as u8;
        if !(i..=vec_idx).any(|idx| scratch.targets.get(idx).copied().unwrap_or(false))
            && !ranges_overlap(removed_base, other, u16::from(removed_count))
            && !in_span_range(src, dst, count)
        {
            if let Some(mapped) = broadcast_scalar_op(op, target_is_b) {
                if temp_dead_after(&ops, &scratch.targets, removed_base, removed_count, vec_idx) {
                    ops[vec_idx] = Op::VecBinS {
                        op: mapped,
                        count,
                        dst,
                        a: other,
                        s: src,
                    };
                    if keep.is_empty() {
                        keep = vec![true; ops.len()];
                    }
                    for j in 0..k {
                        keep[i + j] = false;
                    }
                    changed = true;
                    i = vec_idx + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    shader.ops = if changed { retain_ops(ops, &keep) } else { ops };
}

/// True when `ops` holds two adjacent `Mov`s, the only shape `pack_const_movs` can pack.
pub(super) fn has_adjacent_movs(ops: &[Op]) -> bool {
    ops.windows(2)
        .any(|w| matches!((w[0], w[1]), (Op::Mov { .. }, Op::Mov { .. })))
}

/// True when `ops` holds the `VecMov`-3 plus `ArgDot3` pair `self_seed_arg_dot3` rewrites.
pub(super) fn has_arg_dot3_seed(ops: &[Op]) -> bool {
    ops.windows(2)
        .any(|w| matches!(w[0], Op::VecMov { count: 3, .. }) && matches!(w[1], Op::ArgDot3 { .. }))
}
