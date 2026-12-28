// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loop structure analysis, if-conversion, constant power lowering, and exit-tail conversion.

use super::*;

/// Jump count per op index, so a pass can refuse blocks with an external entry.
pub(super) fn jump_target_counts(ops: &[Op]) -> Vec<u32> {
    let mut counts = vec![0u32; ops.len() + 1];
    for op in ops {
        if let Some(t) = op.jump_target() {
            if let Some(slot) = counts.get_mut(t as usize) {
                *slot += 1;
            }
        }
    }
    counts
}

/// Mask-stack depth before each op, matching `verify_ops`' linear accounting.
pub(super) fn mask_depths(ops: &[Op]) -> Vec<usize> {
    let mut depths = Vec::with_capacity(ops.len());
    let mut depth = 0usize;
    for op in ops {
        depths.push(depth);
        match op {
            Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. } => depth += 1,
            Op::MaskPop | Op::LoopEnd { .. } => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depths
}

/// For each op inside a loop, the `(LoopPush, LoopEnd)` range of the innermost loop, when the
/// innermost enclosing frame is a loop rather than a mask.
pub(super) fn innermost_loops(ops: &[Op]) -> Vec<Option<(usize, usize)>> {
    let mut closes: Vec<Option<usize>> = vec![None; ops.len()];
    let mut stack: Vec<Option<usize>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match op {
            Op::MaskPush { .. } | Op::IfCmp { .. } | Op::ExitIf { .. } | Op::ExitIfCmp { .. } => {
                stack.push(None)
            }
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. } => stack.push(Some(i)),
            Op::MaskPop => {
                stack.pop();
            }
            Op::LoopEnd { .. } => {
                if let Some(Some(open)) = stack.pop() {
                    closes[open] = Some(i);
                }
            }
            _ => {}
        }
    }

    let mut loops = vec![None; ops.len()];
    let mut stack: Vec<Option<usize>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        if let Some(Some(open)) = stack.last().copied() {
            if let Some(close) = closes[open] {
                loops[i] = Some((open, close));
            }
        }
        match op {
            Op::MaskPush { .. } | Op::IfCmp { .. } | Op::ExitIf { .. } | Op::ExitIfCmp { .. } => {
                stack.push(None)
            }
            Op::LoopPush { .. } | Op::LoopLt { .. } | Op::LoopLtAnd { .. } => stack.push(Some(i)),
            Op::MaskPop | Op::LoopEnd { .. } => {
                stack.pop();
            }
            _ => {}
        }
    }
    loops
}

/// Cross-lane ops whose inactive lanes can still change an active lane's result.
pub(super) fn is_cross_lane(op: &Op) -> bool {
    matches!(
        op,
        Op::Sample2D { .. }
            | Op::Sample2DLod { .. }
            | Op::SampleCube { .. }
            | Op::TexelFetch2D { .. }
            | Op::TextureSize2D { .. }
            | Op::DfDx { .. }
            | Op::DfDy { .. }
            | Op::Fwidth { .. }
            | Op::StoreRegIndexed { .. }
    )
}

pub(super) fn op_writes_reg(op: &Op, r: u16) -> bool {
    op.writes_reg(r)
}

pub(super) fn op_reads_range(op: &Op, base: u16, count: u16) -> bool {
    op.reads_in_range(base, u32::from(count))
}

pub(super) fn op_writes_range(op: &Op, base: u16, count: u16) -> bool {
    op.writes_in_range(base, u32::from(count))
}

/// Counts `Jump`/`ReturnVec4`/`Discard` up to each op index, so a pass can ask whether a branch
/// or lane retirement sits inside a range without walking it.
pub(super) fn barrier_counts(ops: &[Op]) -> Vec<u32> {
    let mut counts = Vec::with_capacity(ops.len() + 1);
    counts.push(0);
    for op in ops {
        let step = u32::from(matches!(
            op,
            Op::Jump { .. } | Op::ReturnVec4 { .. } | Op::Discard
        ));
        let last = counts[counts.len() - 1];
        counts.push(last + step);
    }
    counts
}

/// True when `r` can survive the loop's back edge: it is read before an unconditional write, or
/// that write may not run before a read (nested mask, branch, or a read outside its block).
/// Every scan goes through the register's own ref lists, so the cost follows `r`, not the body.
#[allow(clippy::too_many_arguments)]
pub(super) fn loop_carried(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    depths: &[usize],
    barriers: &[u32],
    r: u16,
    top: usize,
    close: usize,
) -> bool {
    let Some(w) = refs
        .writes_of(r)
        .iter()
        .map(|&k| k as usize)
        .filter(|&k| k >= top && k < close)
        .find(|&k| ops[k].writes_all_lanes())
    else {
        return true;
    };
    if refs.read_within(r, top, w) {
        return true;
    }
    let inside = barriers.get(w).copied().unwrap_or(0);
    let plain = depths.get(w).copied() == depths.get(top).copied().map(|d| d + 1)
        && inside == barriers.get(top + 1).copied().unwrap_or(0);
    if plain {
        return false;
    }
    !reads_follow_write(refs, blocks, barriers, r, w, close)
}

/// True when every read of `r` in `w + 1..close` shares the straight-line block of the unmasked
/// write `w`, with no branch or lane retirement between them, so each read observes the value `w`
/// produced in the same iteration.
pub(super) fn reads_follow_write(
    refs: &RegRefs,
    blocks: &[u32],
    barriers: &[u32],
    r: u16,
    w: usize,
    close: usize,
) -> bool {
    let block = blocks.get(w).copied();
    let after = barriers.get(w + 1).copied().unwrap_or(0);
    for &u in refs.reads_of(r) {
        let u = u as usize;
        if u <= w || u >= close {
            continue;
        }
        if blocks.get(u).copied() != block {
            return false;
        }
        if barriers.get(u + 1).copied().unwrap_or(0) != after {
            return false;
        }
    }
    true
}

/// Forward taint closure over a loop body: every register the converted `if`'s masked writes can
/// reach. `None` when the taint hits a cross-lane op, a register that outlives the loop, or more
/// registers than `MAX_IF_TAINT`. A worklist over `RegRefs` visits each op at most once, so the
/// cost is the closure itself rather than a rescan of the body per round.
#[allow(clippy::too_many_arguments)]
#[optimize(size)]
pub(super) fn taint_closure(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    depths: &[usize],
    barriers: &[u32],
    inits: &[bool],
    seeds: &[u16],
    region: (usize, usize),
    body_end: usize,
) -> Option<Vec<bool>> {
    let (top, close) = region;
    if top >= close || close > ops.len() || body_end > close {
        return None;
    }
    let n = refs.len().max(inits.len());
    let mut tainted = vec![false; n];
    let mut visited = vec![false; ops.len()];
    let mut queue: Vec<u16> = Vec::with_capacity(seeds.len());
    for &r in seeds {
        if let Some(slot) = tainted.get_mut(r as usize) {
            if !*slot {
                *slot = true;
                queue.push(r);
            }
        }
    }
    let mut count = queue.len();
    while let Some(r) = queue.pop() {
        for &k in refs.reads_of(r) {
            let k = k as usize;
            if k < body_end || k >= close || visited.get(k).copied().unwrap_or(true) {
                continue;
            }
            visited[k] = true;
            let op = &ops[k];
            if is_cross_lane(op) {
                return None;
            }
            if !op.writes_all_lanes() {
                continue;
            }
            op.mark_tainted_writes(&mut tainted, &mut queue, &mut count);
            if count > MAX_IF_TAINT {
                return None;
            }
        }
    }
    for (r, &t) in tainted.iter().enumerate() {
        if !t {
            continue;
        }
        let r = r as u16;
        if inits.get(r as usize).copied().unwrap_or(false)
            || refs.read_outside(r, top, close + 1)
            || loop_carried(ops, refs, blocks, depths, barriers, r, top, close)
        {
            return None;
        }
    }
    Some(tainted)
}

/// Pure lane-wise ALU that `if_convert` may keep inside a converted block.
pub(super) fn is_convertible_pure(op: Op) -> bool {
    matches!(
        op,
        Op::Mov { .. }
            | Op::Add { .. }
            | Op::Sub { .. }
            | Op::Mul { .. }
            | Op::MulAdd { .. }
            | Op::Div { .. }
            | Op::Neg { .. }
            | Op::Min { .. }
            | Op::Max { .. }
            | Op::Clamp { .. }
            | Op::Abs { .. }
            | Op::Sqrt { .. }
            | Op::Rsqrt { .. }
            | Op::Floor { .. }
            | Op::Fract { .. }
            | Op::Lt { .. }
            | Op::Le { .. }
            | Op::Gt { .. }
            | Op::Ge { .. }
            | Op::Eq { .. }
            | Op::Ne { .. }
            | Op::IntBin { .. }
            | Op::IntUn { .. }
            | Op::And { .. }
            | Op::Or { .. }
            | Op::Not { .. }
            | Op::Select { .. }
            | Op::Dot3 { .. }
            | Op::Cross3 { .. }
            | Op::Norm3 { .. }
            | Op::VecMov { .. }
            | Op::VecBin { .. }
            | Op::VecBinS { .. }
            | Op::VecUn { .. }
            | Op::VecFmaddS { .. }
            | Op::VecFmadd { .. }
            | Op::VecFmsubS { .. }
            | Op::VecSelect { .. }
    )
}

/// Reserves `count` consecutive registers above the current program, if the index space allows.
pub(super) fn alloc_fresh(next: &mut usize, count: usize) -> Option<u16> {
    let end = next.checked_add(count)?;
    if end > u16::MAX as usize + 1 {
        return None;
    }
    let base = *next as u16;
    *next = end;
    Some(base)
}

#[inline(never)]
pub(super) fn max_reg(ops: &[Op]) -> usize {
    let mut max = 0usize;
    for op in ops {
        max = max.max(op.max_read_end()).max(op.max_write_end());
    }
    max
}

pub(super) fn cmp_op(op: CmpOp, dst: u16, a: u16, b: u16) -> Op {
    match op {
        CmpOp::Lt => Op::Lt { dst, a, b },
        CmpOp::Le => Op::Le { dst, a, b },
        CmpOp::Gt => Op::Gt { dst, a, b },
        CmpOp::Ge => Op::Ge { dst, a, b },
        CmpOp::Eq => Op::Eq { dst, a, b },
        CmpOp::Ne => Op::Ne { dst, a, b },
    }
}

/// True when `r` is written by an unmasked op in the same block as `if_pc`, with no read of `r`
/// before that write inside the region, so each iteration starts it from a known value.
pub(super) fn written_before(
    ops: &[Op],
    refs: &RegRefs,
    blocks: &[u32],
    r: u16,
    from: usize,
    if_pc: usize,
) -> bool {
    let block = blocks.get(if_pc).copied();
    let mut first = None;
    for &k in refs.writes_of(r) {
        let k = k as usize;
        if k < from || k >= if_pc || blocks.get(k).copied() != block {
            continue;
        }
        if ops[k].writes_all_lanes() {
            first = Some(k);
            break;
        }
    }
    let Some(k) = first else { return false };
    !refs.read_within(r, from, k)
}

/// Tries to convert the `MaskPush` or `IfCmp` at `i` into branchless `Select`s, returning the
/// block's end and replacement ops.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_convert_if(
    ops: &[Op],
    refs: &RegRefs,
    i: usize,
    jumps_to: &[u32],
    depths: &[usize],
    barriers: &[u32],
    loop_range: Option<(usize, usize)>,
    blocks: &[u32],
    inits: &[bool],
    next_reg: &mut usize,
) -> Option<(usize, Vec<Op>)> {
    let (existing_cond, skip, compare) = match *ops.get(i)? {
        Op::MaskPush { cond, skip } => (Some(cond), skip as usize, None),
        Op::IfCmp { op, a, b, skip } => (None, skip as usize, Some((op, a, b))),
        _ => return None,
    };
    if skip <= i + 1 || skip >= ops.len() {
        return None;
    }
    // `skip` names the `MaskPop` closing an if, or the `MaskElse` of an if/else.
    let (else_at, pop_at) = match *ops.get(skip)? {
        Op::MaskPop => (None, skip),
        Op::MaskElse { skip: pop } => {
            let pop_at = pop as usize;
            if pop_at <= skip + 1
                || pop_at >= ops.len()
                || !matches!(ops.get(pop_at), Some(Op::MaskPop))
            {
                return None;
            }
            (Some(skip), pop_at)
        }
        _ => return None,
    };
    if pop_at - i > 16 {
        return None;
    }
    // Only the head may enter the then arm, only `MaskElse` the else arm, and only the else or
    // the head may name the pop.
    let (then_hi, then_jump_ok) = match else_at {
        Some(e) => (e, jumps_to.get(e).copied() == Some(1)),
        None => (pop_at, true),
    };
    if !then_jump_ok || jumps_to.get(pop_at).copied() != Some(1) {
        return None;
    }
    if jumps_to
        .get(i + 1..then_hi)
        .is_some_and(|w| w.iter().any(|&c| c != 0))
    {
        return None;
    }
    if else_at.is_some()
        && jumps_to
            .get(then_hi + 1..pop_at)
            .is_some_and(|w| w.iter().any(|&c| c != 0))
    {
        return None;
    }
    // Depth 0 is always safe; inside a bare loop it is safe when the masked destinations are
    // loop-local. Any deeper mask, or a mask frame directly enclosing it, is refused.
    let loop_bounds = match depths.get(i).copied().unwrap_or(0) {
        0 => None,
        1 => Some(loop_range?),
        _ => return None,
    };
    let mut next = *next_reg;
    let (cond, compare_op) = match compare {
        Some((op, a, b)) => {
            let dst = alloc_fresh(&mut next, 1)?;
            (dst, Some(cmp_op(op, dst, a, b)))
        }
        None => (existing_cond?, None),
    };
    // Seed the forward taint with every register the masked body writes, then prove the whole
    // closure stays inside the loop. `written_before` keeps each destination's false branch valid.
    let taint = match loop_bounds {
        Some(region) => {
            let mut seeds = Vec::new();
            for op in &ops[i + 1..pop_at] {
                op.collect_writes(&mut seeds);
            }
            Some(taint_closure(
                ops,
                refs,
                blocks,
                depths,
                barriers,
                inits,
                &seeds,
                region,
                pop_at + 1,
            )?)
        }
        None => None,
    };
    let local = |r: u16| match (loop_bounds, taint.as_ref()) {
        (Some((top, _)), Some(set)) => {
            written_before(ops, refs, blocks, r, top, i)
                && set.get(r as usize).copied().unwrap_or(false)
        }
        _ => true,
    };

    let mut block = Vec::with_capacity(pop_at - i + 1);
    if let Some(op) = compare_op {
        block.push(op);
    }
    let arms = match else_at {
        Some(e) => [(i + 1, e, false), (e + 1, pop_at, true)],
        None => [(i + 1, pop_at, false), (0, 0, false)],
    };
    for (lo, hi, in_else) in arms {
        for op in &ops[lo..hi] {
            match *op {
                Op::MaskedMov { dst, src } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let (t, f) = if in_else { (dst, src) } else { (src, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::VecMaskedMov { count, dst, src } => {
                    for k in 0..u16::from(count) {
                        let d = dst.wrapping_add(k);
                        if d == cond || !local(d) {
                            return None;
                        }
                    }
                    let (t, f) = if in_else { (dst, src) } else { (src, dst) };
                    block.push(Op::VecSelect {
                        count,
                        dst,
                        cond,
                        t,
                        f,
                    });
                }
                Op::MaskedAdd { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Add { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedSub { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Sub { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedMul { dst, a, b } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::Mul { dst: tmp, a, b });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::MaskedMulAdd { dst, a, b, c } => {
                    if dst == cond || !local(dst) {
                        return None;
                    }
                    let tmp = alloc_fresh(&mut next, 1)?;
                    block.push(Op::MulAdd { dst: tmp, a, b, c });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::Select { dst, cond, t, f });
                }
                Op::VecMaskedFmaddS {
                    count,
                    dst,
                    a,
                    s,
                    c,
                } => {
                    for k in 0..u16::from(count) {
                        let d = dst.wrapping_add(k);
                        if d == cond || !local(d) {
                            return None;
                        }
                    }
                    let tmp = alloc_fresh(&mut next, usize::from(count))?;
                    block.push(Op::VecFmaddS {
                        count,
                        dst: tmp,
                        a,
                        s,
                        c,
                    });
                    let (t, f) = if in_else { (dst, tmp) } else { (tmp, dst) };
                    block.push(Op::VecSelect {
                        count,
                        dst,
                        cond,
                        t,
                        f,
                    });
                }
                other if is_convertible_pure(other) => {
                    let mut writes = SmallRegs::new();
                    writes.collect_from(&other, true);
                    let fresh = !writes
                        .iter()
                        .any(|r| r == cond || refs.read_outside(r, i, pop_at + 1));
                    if !fresh {
                        return None;
                    }
                    block.push(other);
                }
                _ => return None,
            }
        }
    }
    if block.len() > pop_at - i + 1 {
        return None;
    }
    *next_reg = next;
    Some((pop_at, block))
}

/// Converts a tiny `if` whose body only writes fresh temps and mask-merges registers into
/// branchless `Select`s, handling both `MaskPush` and fused `IfCmp` forms. Returns `None` when no
/// such head exists, so a branch-free shader keeps its op vector and skips the dataflow indexes.
#[inline(never)]
#[allow(clippy::box_collection)]
pub(super) fn if_convert(
    ops: &[Op],
    next_reg: &mut usize,
    inits: &[bool],
    loops: bool,
    refs: &mut RegRefs,
) -> Option<Box<Vec<Op>>> {
    if !has_if_head(ops) {
        return None;
    }
    let jumps_to = jump_target_counts(ops);
    let depths = mask_depths(ops);
    let barriers = barrier_counts(ops);
    // Loop bodies are converted after vectorization so their masked moves coalesce first.
    let loop_ranges = if loops {
        innermost_loops(ops)
    } else {
        vec![None; ops.len()]
    };
    let blocks = block_ids(ops);
    refs.rebuild(ops, max_reg(ops).max(inits.len()));
    let refs = &*refs;
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some((i_end, block)) = try_convert_if(
            ops,
            refs,
            i,
            &jumps_to,
            &depths,
            &barriers,
            loop_ranges[i],
            &blocks,
            inits,
            next_reg,
        ) {
            for slot in &mut remap[i + 1..i_end] {
                *slot = out.len() as u32;
            }
            out.extend(block);
            remap[i_end] = out.len() as u32;
            i = i_end + 1;
            continue;
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    Some(Box::new(out))
}

/// True when `ops` holds a `MaskPush` or `IfCmp`, the only heads `if_convert` can rewrite.
pub(super) fn has_if_head(ops: &[Op]) -> bool {
    ops.iter()
        .any(|op| matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. }))
}

/// Runs `if_convert` until a pass converts nothing, so chained `if`s become one straight block
/// (each converted `if` drops the control op that kept the next one in a separate block).
#[inline(never)]
pub(super) fn if_convert_fixpoint(
    ops: &[Op],
    next_reg: &mut usize,
    inits: &[bool],
    refs: &mut RegRefs,
) -> Option<Vec<Op>> {
    let mut current = *if_convert(ops, next_reg, inits, true, refs)?;
    for _ in 0..7 {
        let before = branch_heads(&current);
        let Some(next) = if_convert(&current, next_reg, inits, true, refs) else {
            break;
        };
        current = *next;
        if branch_heads(&current) == before {
            break;
        }
    }
    Some(current)
}

pub(super) fn branch_heads(ops: &[Op]) -> usize {
    let mut count = 0;
    for op in ops {
        count += usize::from(matches!(op, Op::IfCmp { .. } | Op::MaskPush { .. }));
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
    }
    count
}

/// Constant bit patterns of every register the per-invocation ops never write, plus the
/// `setup_ops` copies of them, so a pass can treat them as draw constants.
pub(super) fn immutable_consts(shader: &CompiledShader) -> RegMap<u32> {
    let mut written = vec![false; shader.num_regs];
    for op in &shader.ops {
        mark_writes(op, &mut written, true);
    }
    dense_reg_values(shader, &written)
}

/// Highest `Mul` count a `Pow` chain may expand to: every integer exponent in `2..=128` fits
/// (127 needs 12), and one `Pow` dispatch evaluates a `log2` and an `exp2` polynomial per quad.
pub(super) const MAX_POW_MULS: u32 = 12;

/// `Mul` count of a left-to-right square-and-multiply chain for `n >= 2`.
pub(super) fn pow_mul_count(n: u32) -> u32 {
    (31 - n.leading_zeros()) + (n.count_ones() - 1)
}

/// Square-and-multiply chain for `x^n`, or `None` when `n` is not a cheap exact integer. `dst`
/// only receives the last `Mul`, so `dst == a` never clobbers the operand before its final read.
/// `pow` is undefined for `x < 0` in GLSL ES, and for `x >= 0` this matches it up to rounding
/// while dropping the `log2`/`exp2` pair (and the `log2(0)` clamp) entirely.
pub(super) fn pow_chain(exp: f32, dst: u16, a: u16, next: &mut usize) -> Option<Vec<Op>> {
    if !exp.is_finite() || !(2.0..=128.0).contains(&exp) || exp.fract() != 0.0 {
        return None;
    }
    let n = exp as u32;
    if n < 2 || pow_mul_count(n) > MAX_POW_MULS {
        return None;
    }
    let total = pow_mul_count(n) as usize;
    let mut chain = Vec::with_capacity(total);
    let mut acc = a;
    let mut emitted = 0usize;
    for k in (0..31 - n.leading_zeros()).rev() {
        let dest = if emitted + 1 == total {
            dst
        } else {
            alloc_fresh(next, 1)?
        };
        chain.push(Op::Mul {
            dst: dest,
            a: acc,
            b: acc,
        });
        acc = dest;
        emitted += 1;
        if n & (1 << k) != 0 {
            let dest = if emitted + 1 == total {
                dst
            } else {
                alloc_fresh(next, 1)?
            };
            chain.push(Op::Mul {
                dst: dest,
                a: acc,
                b: a,
            });
            acc = dest;
            emitted += 1;
        }
    }
    (emitted == total).then_some(chain)
}

/// Positive magnitude of a negative integer exponent that folds to `(1 / x)^n`, else `None`.
pub(super) fn neg_pow_magnitude(exp: f32) -> Option<u32> {
    if !exp.is_finite() || exp.fract() != 0.0 || !(-128.0..=-1.0).contains(&exp) {
        return None;
    }
    Some((-exp) as u32)
}

/// `pow(x, -n)` for `1 <= n <= 128`, as `(1 / x)^n`. Reciprocating first keeps the chain from
/// overflowing where the result is still representable (`pow(2.0, -128.0)` is `2^-128`), and
/// `1 / 0` is `+inf`, so `x == 0` saturates to `+inf` exactly as IEEE `pow` does.
pub(super) fn pow_neg_chain(
    n: u32,
    dst: u16,
    a: u16,
    one: u16,
    next: &mut usize,
) -> Option<Vec<Op>> {
    if n == 1 {
        return Some(vec![Op::Div { dst, a: one, b: a }]);
    }
    let mut trial = *next;
    let recip = alloc_fresh(&mut trial, 1)?;
    let mut chain = pow_chain(n as f32, dst, recip, &mut trial)?;
    chain.insert(
        0,
        Op::Div {
            dst: recip,
            a: one,
            b: a,
        },
    );
    *next = trial;
    Some(chain)
}

/// `(n, negative)` where `exp` is `±(n + 0.5)` with `1 <= n <= 127`, else `None`. Doubling a
/// half-integer is exact, so the odd-integer test is exact for every `f32` in range.
pub(super) fn half_pow_magnitude(exp: f32) -> Option<(u32, bool)> {
    let twice = exp * 2.0;
    if !twice.is_finite() || twice.fract() != 0.0 || !(-127.0..=255.0).contains(&twice) {
        return None;
    }
    let twice = twice as i32;
    if twice % 2 == 0 {
        return None;
    }
    let n = (twice.unsigned_abs() - 1) / 2;
    (n >= 1).then_some((n, twice < 0))
}

/// `pow(x, ±(n + 0.5))` for `1 <= n <= 127`: the exact integer `Mul` chain for `x^n` times one
/// `Sqrt`, or `Rsqrt` after reciprocating, so `pow(1e3, -14.5)` cannot overflow `x^n` first.
/// `dst` only receives the last op. Returns the chain and the `1.0` register it had to make.
pub(super) fn pow_half_chain(
    n: u32,
    negative: bool,
    dst: u16,
    a: u16,
    one: Option<u16>,
    next: &mut usize,
) -> Option<(Vec<Op>, Option<u16>)> {
    let mut trial = *next;
    let mut chain = Vec::with_capacity(4 + pow_mul_count(n) as usize);
    let mut created = None;
    let mut base = a;
    if negative {
        let one = match one {
            Some(reg) => reg,
            None => {
                let reg = alloc_fresh(&mut trial, 1)?;
                created = Some(reg);
                reg
            }
        };
        let recip = alloc_fresh(&mut trial, 1)?;
        chain.push(Op::Div {
            dst: recip,
            a: one,
            b: a,
        });
        base = recip;
    }
    let mut acc = base;
    if n >= 2 {
        let int = alloc_fresh(&mut trial, 1)?;
        chain.extend(pow_chain(n as f32, int, base, &mut trial)?);
        acc = int;
    }
    let root = alloc_fresh(&mut trial, 1)?;
    if negative {
        chain.push(Op::Rsqrt { dst: root, src: a });
    } else {
        chain.push(Op::Sqrt { dst: root, src: a });
    }
    chain.push(Op::Mul {
        dst,
        a: acc,
        b: root,
    });
    *next = trial;
    Some((chain, created))
}

/// The register holding `1.0`, materializing the constant the first time an exponent needs it.
pub(super) fn one_const(
    one_reg: &mut Option<u16>,
    created: &mut Vec<(u16, f32)>,
    next: &mut usize,
) -> Option<u16> {
    if let Some(r) = *one_reg {
        return Some(r);
    }
    let r = alloc_fresh(next, 1)?;
    created.push((r, 1.0));
    *one_reg = Some(r);
    Some(r)
}

/// Replaces `Pow` with a draw-constant exponent by its cheapest exact form, so Phong shininess
/// and Schlick `pow(x, 5.0)` stop paying the per-quad transcendental. Runs after copy propagation
/// so a negative literal's `Neg` of a constant has already resolved to the constant register.
/// Returns whether it rewrote anything, so the caller can re-run the peephole over the new ops.
#[inline(never)]
pub(super) fn reduce_const_pow(shader: &mut CompiledShader) -> bool {
    // A shader with no `Pow` has nothing to rewrite, so the constant table is not worth building.
    if !shader.ops.iter().any(|op| matches!(op, Op::Pow { .. })) {
        return false;
    }
    let known = immutable_consts(shader);
    if known.is_empty() {
        return false;
    }
    let mut one_reg = known
        .iter()
        .find(|(_, bits)| *bits == 1.0f32.to_bits())
        .map(|(r, _)| r);
    let mut next = shader.num_regs;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut out: Vec<Op> = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut changed = false;
    for (i, op) in shader.ops.iter().enumerate() {
        remap[i] = out.len() as u32;
        let Op::Pow { dst, a, b } = *op else {
            out.push(*op);
            continue;
        };
        let Some(bits) = known.get(b) else {
            out.push(*op);
            continue;
        };
        let exp = f32::from_bits(bits);
        if exp == 0.0 {
            let Some(src) = one_const(&mut one_reg, &mut created, &mut next) else {
                out.push(*op);
                continue;
            };
            out.push(Op::Mov { dst, src });
            changed = true;
        } else if exp == 1.0 {
            out.push(Op::Mov { dst, src: a });
            changed = true;
        } else if exp == 0.5 {
            out.push(Op::Sqrt { dst, src: a });
            changed = true;
        } else if exp == -0.5 {
            out.push(Op::Rsqrt { dst, src: a });
            changed = true;
        } else if exp == 0.25 {
            let mut trial = next;
            let Some(first) = alloc_fresh(&mut trial, 1) else {
                out.push(*op);
                continue;
            };
            out.push(Op::Sqrt { dst: first, src: a });
            out.push(Op::Sqrt { dst, src: first });
            next = trial;
            changed = true;
        } else if let Some((n, negative)) = half_pow_magnitude(exp) {
            let mut trial = next;
            let one = if negative { one_reg } else { None };
            match pow_half_chain(n, negative, dst, a, one, &mut trial) {
                Some((chain, materialized)) => {
                    out.extend(chain);
                    if let Some(reg) = materialized {
                        created.push((reg, 1.0));
                        one_reg = Some(reg);
                    }
                    next = trial;
                    changed = true;
                }
                None => out.push(*op),
            }
        } else if let Some(mag) = neg_pow_magnitude(exp) {
            let Some(one) = one_const(&mut one_reg, &mut created, &mut next) else {
                out.push(*op);
                continue;
            };
            match pow_neg_chain(mag, dst, a, one, &mut next) {
                Some(chain) => {
                    out.extend(chain);
                    changed = true;
                }
                None => out.push(*op),
            }
        } else {
            match pow_chain(exp, dst, a, &mut next) {
                Some(chain) => {
                    out.extend(chain);
                    changed = true;
                }
                None => out.push(*op),
            }
        }
    }
    if !changed {
        return false;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    shader.num_regs = next;
    shader.const_inits.append(&mut created);
    true
}

/// Destination slot and width of a pure-ALU op an exit tail may hoist onto fresh registers.
pub(super) fn tail_alu_dst(op: &mut Op) -> Option<(&mut u16, u16)> {
    match op {
        Op::Mov { dst, .. }
        | Op::Add { dst, .. }
        | Op::Sub { dst, .. }
        | Op::Mul { dst, .. }
        | Op::MulAdd { dst, .. }
        | Op::Div { dst, .. }
        | Op::Mod { dst, .. }
        | Op::FloorMod { dst, .. }
        | Op::Neg { dst, .. }
        | Op::Min { dst, .. }
        | Op::Max { dst, .. }
        | Op::Clamp { dst, .. }
        | Op::Abs { dst, .. }
        | Op::Sqrt { dst, .. }
        | Op::Rsqrt { dst, .. }
        | Op::Floor { dst, .. }
        | Op::Fract { dst, .. }
        | Op::Exp2 { dst, .. }
        | Op::Log2 { dst, .. }
        | Op::Lt { dst, .. }
        | Op::Le { dst, .. }
        | Op::Gt { dst, .. }
        | Op::Ge { dst, .. }
        | Op::Eq { dst, .. }
        | Op::Ne { dst, .. }
        | Op::And { dst, .. }
        | Op::Or { dst, .. }
        | Op::Not { dst, .. }
        | Op::Select { dst, .. }
        | Op::IntBin { dst, .. }
        | Op::IntUn { dst, .. }
        | Op::Dot3 { dst, .. } => Some((dst, 1)),
        Op::VecMov { count, dst, .. }
        | Op::VecBin { count, dst, .. }
        | Op::VecBinS { count, dst, .. }
        | Op::VecUn { count, dst, .. }
        | Op::VecFmaddS { count, dst, .. }
        | Op::VecFmadd { count, dst, .. }
        | Op::VecFmsubS { count, dst, .. }
        | Op::VecSelect { count, dst, .. } => Some((dst, u16::from(*count))),
        _ => None,
    }
}

/// True when `op` reads a register in `blocked` that `env` does not remap.
#[inline(never)]
pub(super) fn reads_blocked(op: &Op, blocked: &[u16], env: &RegMap<u16>) -> bool {
    blocked.iter().any(|&r| !env.contains(r) && op.reads_reg(r))
}

/// Rewrites one arm of an exit tail: pure ALU ops move onto fresh registers so the two arms never
/// clobber each other, and masked moves are recorded instead of executed. `blocked` holds the
/// registers the other arm wrote, which this arm must not read through its own environment.
#[optimize(size)]
pub(super) fn rewrite_tail_branch(
    branch: &[Op],
    env: &mut RegMap<u16>,
    masked: &mut RegMap<u16>,
    alu: &mut Vec<u16>,
    blocked: &[u16],
    next: &mut usize,
) -> Option<Vec<Op>> {
    let mut out = Vec::with_capacity(branch.len());
    for &op in branch {
        match op {
            Op::MaskedMov { dst, src } => {
                let value = env.get(src).unwrap_or(src);
                masked.insert(dst, value);
                env.insert(dst, value);
            }
            Op::VecMaskedMov { count, dst, src } => {
                for k in 0..u16::from(count) {
                    let (d, s) = (dst.wrapping_add(k), src.wrapping_add(k));
                    let value = env.get(s).unwrap_or(s);
                    masked.insert(d, value);
                    env.insert(d, value);
                }
            }
            _ => {
                let mut renamed = op;
                if reads_blocked(&renamed, blocked, env) {
                    return None;
                }
                let (old_dst, width) = {
                    let (dst, width) = tail_alu_dst(&mut renamed)?;
                    (*dst, width)
                };
                {
                    let mut state = ScalarReadState::new(ScalarReadMap::Regs(&*env));
                    renamed.for_each_scalar_read_mut(&mut state);
                }
                renamed.for_each_read_range_mut(|base, _| {
                    if let Some(value) = env.get(*base) {
                        *base = value;
                    }
                });
                let fresh = alloc_fresh(next, usize::from(width))?;
                if let Some((dst, _)) = tail_alu_dst(&mut renamed) {
                    *dst = fresh;
                }
                for k in 0..width {
                    alu.push(old_dst.wrapping_add(k));
                    env.insert(old_dst.wrapping_add(k), fresh.wrapping_add(k));
                }
                out.push(renamed);
            }
        }
    }
    Some(out)
}

/// True when every write to `flag` before `at` stores a constant `1.0`, so the flag holds in every
/// lane there and the fall-through arm of an exit tail matches a plain `Select`.
#[inline(never)]
pub(super) fn flag_always_one(ops: &[Op], at: usize, flag: u16, consts: &RegMap<u32>) -> bool {
    let mut seen = false;
    for op in &ops[..at] {
        if !op.writes_reg(flag) {
            continue;
        }
        match *op {
            Op::Mov { dst, src } if dst == flag => match consts.get(src) {
                Some(bits) if f32::from_bits(bits) == 1.0 => seen = true,
                _ => return false,
            },
            _ => return false,
        }
    }
    seen
}

/// True when `r` is a draw constant with exactly the bits of `0.0`.
pub(super) fn is_zero_const(r: u16, consts: &RegMap<u32>) -> bool {
    consts.get(r) == Some(0)
}

/// Fuses the `if (c) <tail>; return a; return b;` an inlined function ends in into branchless
/// `Select`s. `EndIfExit` gates the fall-through on the function's still-running flag, so the
/// whole window sits at one mask depth and both arms are pure ALU over dead temporaries.
/// Returns `None` when no `MaskPush`/`IfCmp` head or no `EndIfExit` gate exists.
#[inline(never)]
#[optimize(size)]
pub(super) fn if_convert_exit_tails(
    ops: &[Op],
    next_reg: &mut usize,
    consts: &RegMap<u32>,
) -> Option<Vec<Op>> {
    if !has_if_head(ops) || !ops.iter().any(|op| matches!(op, Op::EndIfExit { .. })) {
        return None;
    }
    let targets = jump_target_counts(ops);
    let depths = mask_depths(ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    // Mask frames on the current push chain, with the register each frame's mask is a subset of.
    let mut frames: Vec<Option<u16>> = Vec::new();
    let mut loops = 0usize;
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some((i_end, block)) =
            try_convert_exit_tail(ops, i, &targets, &depths, &frames, loops, consts, next_reg)
        {
            for slot in &mut remap[i + 1..i_end] {
                *slot = out.len() as u32;
            }
            out.extend(block);
            remap[i_end] = out.len() as u32;
            i = i_end + 1;
            continue;
        }
        match ops[i] {
            Op::MaskPush { cond, .. } => frames.push(Some(cond)),
            Op::ExitIf { flag, .. } | Op::ExitIfCmp { flag, .. } => frames.push(Some(flag)),
            Op::LoopLtAnd { flag, .. } => {
                frames.push(Some(flag));
                loops += 1;
            }
            Op::IfCmp { .. } => frames.push(None),
            Op::LoopPush { .. } | Op::LoopLt { .. } => {
                frames.push(None);
                loops += 1;
            }
            Op::MaskPop => {
                frames.pop();
            }
            Op::LoopEnd { .. } => {
                frames.pop();
                loops = loops.saturating_sub(1);
            }
            _ => {}
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    Some(out)
}

/// Converts the `if`/`EndIfExit`/`MaskPop` window at `i` into branchless `Select`s.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn try_convert_exit_tail(
    ops: &[Op],
    i: usize,
    targets: &[u32],
    depths: &[usize],
    frames: &[Option<u16>],
    loops: usize,
    consts: &RegMap<u32>,
    next_reg: &mut usize,
) -> Option<(usize, Vec<Op>)> {
    let (cond_reg, compare, e) = match *ops.get(i)? {
        Op::MaskPush { cond, skip } => (Some(cond), None, skip as usize),
        Op::IfCmp { op, a, b, skip } => (None, Some((op, a, b)), skip as usize),
        _ => return None,
    };
    if e <= i + 1 || e >= ops.len() {
        return None;
    }
    let Op::EndIfExit { flag, skip: p } = *ops.get(e)? else {
        return None;
    };
    let p = p as usize;
    if p <= e || p >= ops.len() || !matches!(ops.get(p), Some(Op::MaskPop)) {
        return None;
    }
    if e - i - 1 > 16 || p - e - 1 > 16 {
        return None;
    }
    // Only the push may name the `EndIfExit`, and only the `EndIfExit` may name the pop.
    if targets[i + 1..e].iter().any(|&c| c != 0) || targets[e] != 1 {
        return None;
    }
    if targets[e + 1..p].iter().any(|&c| c != 0) || targets[p] != 1 {
        return None;
    }
    // The fall-through arm runs where the flag is still set, so a plain `Select` over the whole
    // enclosing mask must agree with it. An enclosing gate on the flag proves it directly; at the
    // top level the flag's every prior write is the function's constant `1.0` seed.
    if !frames.contains(&Some(flag)) && (loops > 0 || !flag_always_one(ops, i, flag, consts)) {
        return None;
    }

    let mut next = *next_reg;
    let bound = max_reg(ops).max(next);
    let mut then_env = RegMap::new(bound);
    let mut else_env = RegMap::new(bound);
    let mut then_masked = RegMap::new(bound);
    let mut else_masked = RegMap::new(bound);
    let (mut then_alu, mut else_alu) = (Vec::new(), Vec::new());
    let then_ops = rewrite_tail_branch(
        &ops[i + 1..e],
        &mut then_env,
        &mut then_masked,
        &mut then_alu,
        &[],
        &mut next,
    )?;
    let else_ops = rewrite_tail_branch(
        &ops[e + 1..p],
        &mut else_env,
        &mut else_masked,
        &mut else_alu,
        &then_alu,
        &mut next,
    )?;
    if then_alu.contains(&flag) || else_alu.contains(&flag) {
        return None;
    }
    if then_masked
        .get(flag)
        .is_some_and(|v| !is_zero_const(v, consts))
    {
        return None;
    }
    if else_masked
        .get(flag)
        .is_some_and(|v| !is_zero_const(v, consts))
    {
        return None;
    }
    // A hoisted arm output no longer exists in its original register, so anything outside the
    // window that reads it would observe the pre-window value instead.
    let mut outside = vec![false; max_reg(ops)];
    if loops == 0 {
        for op in &ops[p + 1..] {
            mark_reads(op, &mut outside, true);
        }
    } else {
        for (j, op) in ops.iter().enumerate() {
            if j < i || j > p {
                mark_reads(op, &mut outside, true);
            }
        }
    }
    if then_alu
        .iter()
        .chain(&else_alu)
        .any(|r| outside.get(*r as usize).copied().unwrap_or(false))
    {
        return None;
    }

    let mut block: Vec<Op> = Vec::with_capacity(then_ops.len() + else_ops.len() + 8);
    let cond = match compare {
        Some((op, a, b)) => {
            let c = alloc_fresh(&mut next, 1)?;
            block.push(cmp_op(op, c, a, b));
            c
        }
        None => {
            let c = cond_reg?;
            if then_masked.contains(c) || else_masked.contains(c) {
                return None;
            }
            c
        }
    };
    block.extend(then_ops);
    block.extend(else_ops);
    let mut pairs: Vec<(u16, u16, u16)> = Vec::new();
    let mut dsts: Vec<u16> = then_masked
        .iter()
        .map(|(r, _)| r)
        .chain(else_masked.iter().map(|(r, _)| r))
        .collect();
    dsts.sort_unstable();
    dsts.dedup();
    for r in dsts.into_iter().filter(|&r| r != flag) {
        let t = then_masked.get(r).unwrap_or(r);
        let f = else_masked.get(r).unwrap_or(r);
        if t != r || f != r {
            pairs.push((r, t, f));
        }
    }
    // A hoisted arm output no longer exists in its own register, so an arm that reads it would
    // merge the pre-window value instead of the tail's.
    if pairs.iter().any(|&(_, t, f)| {
        then_alu.contains(&t)
            || else_alu.contains(&t)
            || then_alu.contains(&f)
            || else_alu.contains(&f)
    }) {
        return None;
    }
    // Inside a mask the merged value lands in a fresh run first, so the selects pack into one
    // `VecSelect` and the merges into one `VecMaskedMov`; inactive outer lanes stay untouched.
    if depths.get(i).copied().unwrap_or(0) == 0 {
        for &(r, t, f) in &pairs {
            block.push(Op::Select { dst: r, cond, t, f });
        }
    } else if !pairs.is_empty() {
        let base = alloc_fresh(&mut next, pairs.len())?;
        for (k, &(_, t, f)) in pairs.iter().enumerate() {
            block.push(Op::Select {
                dst: base.wrapping_add(k as u16),
                cond,
                t,
                f,
            });
        }
        for (k, &(r, _, _)) in pairs.iter().enumerate() {
            block.push(Op::MaskedMov {
                dst: r,
                src: base.wrapping_add(k as u16),
            });
        }
    }
    if outside.get(flag as usize).copied().unwrap_or(false) {
        match else_masked.get(flag) {
            Some(src) => block.push(Op::MaskedMov { dst: flag, src }),
            None => block.push(Op::MaskedClearIf { dst: flag, cond }),
        }
    }
    *next_reg = next;
    Some((p, block))
}
