// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Linear-scan register allocation, copy coalescing, and fast-path rematerialization.

use super::*;

/// Runs of consecutive registers that some op addresses as one range.
pub(super) struct Groups {
    pub(super) of: Vec<usize>,
    pub(super) starts: Vec<usize>,
    pub(super) n: usize,
}

impl Groups {
    pub(super) fn new(shader: &CompiledShader, n: usize) -> Groups {
        // `linked[r]`: r and r + 1 belong to one contiguous operand range.
        let mut linked = vec![false; n];
        for op in shader.setup_ops.iter().chain(&shader.ops) {
            op.for_each_range(|base, len| {
                for r in base as usize..(base as usize).saturating_add(len).saturating_sub(1) {
                    if let Some(slot) = linked.get_mut(r) {
                        *slot = true;
                    }
                }
            });
        }
        let mut of = vec![0; n];
        let mut starts = Vec::new();
        for r in 0..n {
            if r == 0 || !linked[r - 1] {
                starts.push(r);
            }
            of[r] = starts.len() - 1;
        }
        Groups { of, starts, n }
    }

    pub(super) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(super) fn size(&self, g: usize) -> usize {
        self.starts.get(g + 1).copied().unwrap_or(self.n) - self.starts[g]
    }

    pub(super) fn assign(&self, g: usize, to: usize, map: &mut [u16]) {
        let start = self.starts[g];
        let size = self.size(g);
        let Some(slots) = map.get_mut(start..start + size) else {
            return;
        };
        for (k, slot) in slots.iter_mut().enumerate() {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = (to + k) as u16;
        }
    }
}

/// Groups shared between draw setup and the body must survive every invocation.
pub(super) fn pinned_groups(shader: &CompiledShader, groups: &Groups) -> Vec<bool> {
    let mut pinned = vec![false; groups.len()];
    let mut setup = vec![false; groups.len()];
    let mut body = vec![false; groups.len()];
    let mut seen = vec![false; groups.n];
    let inits = shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r));
    for r in inits {
        setup[groups.of[r as usize]] = true;
        seen[r as usize] = true;
    }
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let g = groups.of[r as usize];
            setup[g] = true;
            if !seen[r as usize] {
                pinned[g] = true;
            }
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            setup[groups.of[r as usize]] = true;
            if op.writes_all_lanes() {
                seen[r as usize] = true;
            }
        }
    }
    for op in &shader.ops {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            body[groups.of[r as usize]] = true;
        }
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            body[groups.of[r as usize]] = true;
        }
    }
    let control = shader.setup_ops.iter().any(Op::is_control);
    for g in 0..groups.len() {
        pinned[g] |= setup[g] && (body[g] || control);
    }
    pinned
}

/// Groups whose registers an output store reads.
pub(super) fn output_source_groups(shader: &CompiledShader, groups: &Groups) -> Vec<bool> {
    let mut marked = vec![false; groups.len()];
    let mut mark = |reg: u16| {
        if let Some(&g) = groups.of.get(reg as usize) {
            marked[g] = true;
        }
    };
    for op in &shader.ops {
        match *op {
            Op::StoreOutput { src, .. } => mark(src),
            Op::VecStoreOutput { src, count, .. } => {
                for offset in 0..u16::from(count) {
                    mark(src.wrapping_add(offset));
                }
            }
            _ => {}
        }
    }
    marked
}

#[derive(Clone, Copy)]
pub(super) struct Interval {
    pub(super) start: usize,
    pub(super) end: usize,
    /// Every register of the group is first written in all lanes before any read.
    pub(super) written_first: bool,
}

/// The first and last op that reads or writes each group. A masked write counts as a read,
/// since it keeps the inactive lanes.
pub(super) fn live_intervals(ops: &[Op], groups: &Groups) -> Vec<Option<Interval>> {
    let mut intervals: Vec<Option<Interval>> = vec![None; groups.len()];
    let mut seen = vec![false; groups.n];
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let mut touch = |r: u16, full_write: bool| {
            let Some(&g) = groups.of.get(r as usize) else {
                return;
            };
            let first = match seen.get_mut(r as usize) {
                Some(slot) => !std::mem::replace(slot, true),
                None => false,
            };
            let iv = intervals[g].get_or_insert(Interval {
                start: i,
                end: i,
                written_first: true,
            });
            iv.end = i;
            if first && !full_write {
                iv.written_first = false;
            }
        };
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            touch(r, false);
        }
        writes.clear();
        op.collect_writes(&mut writes);
        let full = op.writes_all_lanes();
        for &r in &writes {
            touch(r, full);
        }
    }
    intervals
}

/// A value live across a loop's back edge must keep its register for the whole loop: one that
/// is live into or out of the loop, or read in an iteration before that iteration writes it.
pub(super) fn extend_over_loops(ops: &[Op], intervals: &mut [Option<Interval>], pinned: &[bool]) {
    let mut loops: Vec<(usize, usize)> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| match *op {
            Op::LoopEnd { target } | Op::Jump { target } if (target as usize) <= i => {
                Some((target as usize, i))
            }
            _ => None,
        })
        .collect();
    // Innermost first, so an extension an inner loop forces is already in place when its enclosing
    // loop is checked and properly nested loops settle in one sweep.
    loops.sort_by_key(|&(start, _)| std::cmp::Reverse(start));
    let groups: Vec<usize> = (0..intervals.len())
        .filter(|&g| !pinned.get(g).copied().unwrap_or(false))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &(top, end) in &loops {
            for &g in &groups {
                let Some(iv) = intervals[g].as_mut() else {
                    continue;
                };
                if iv.end < top || iv.start > end {
                    continue;
                }
                let inside = iv.start >= top && iv.end <= end;
                if inside && iv.written_first {
                    continue;
                }
                if iv.start > top || iv.end < end {
                    iv.start = iv.start.min(top);
                    iv.end = iv.end.max(end);
                    changed = true;
                }
            }
        }
    }
}

/// The first `size` consecutive registers all free before op `start`. A register freed by op
/// `start` itself is not reused there, so no op reads and writes one shared register.
pub(super) fn first_free_run(busy_until: &[usize], size: usize, start: usize) -> usize {
    let mut run = 0;
    for p in 0.. {
        let free = busy_until.get(p).is_none_or(|&end| end < start);
        run = if free { run + 1 } else { 0 };
        if run == size {
            return p + 1 - size;
        }
    }
    unreachable!("the run always fits past the end")
}

/// Renumbers registers so values whose live ranges do not overlap share one, shrinking the
/// register file (64 bytes per register) to fit the L1 cache. Contiguous operand ranges and
/// draw-level values keep dedicated, consecutive registers.
#[inline(never)]
pub(super) fn allocate_registers(shader: &mut CompiledShader) {
    let n = shader.num_regs;
    if n == 0 {
        return;
    }
    let groups = Groups::new(shader, n);
    let mut intervals = live_intervals(&shader.ops, &groups);
    let mut pinned = pinned_groups(shader, &groups);
    // A body value read before its first write can survive from a previous draw. One an output
    // store reads must also not pick up an earlier value in the same slot, so it keeps a
    // register of its own even when the body has no setup ops.
    let output_sources = output_source_groups(shader, &groups);
    let has_setup = !shader.setup_ops.is_empty();
    for (g, iv) in intervals.iter().enumerate() {
        if iv.is_some_and(|iv| !iv.written_first) && (has_setup || output_sources[g]) {
            pinned[g] = true;
        }
    }
    extend_over_loops(&shader.ops, &mut intervals, &pinned);
    let (copies, loop_share) = copy_sources(shader, &groups, &pinned, &intervals);

    let mut map = vec![u16::MAX; n];
    let mut next = 0usize;
    for g in (0..groups.len()).filter(|&g| pinned[g]) {
        groups.assign(g, next, &mut map);
        next += groups.size(g);
    }
    let base = next;

    let mut setup_intervals = live_intervals(&shader.setup_ops, &groups);
    for iv in setup_intervals.iter_mut().flatten() {
        iv.start += 1;
        iv.end += 1;
    }
    for r in shader
        .const_inits
        .iter()
        .map(|&(r, _)| r)
        .chain(shader.uniform_inits.iter().map(|&(r, _)| r))
    {
        let g = groups.of[r as usize];
        let iv = setup_intervals[g].get_or_insert(Interval {
            start: 0,
            end: 0,
            written_first: true,
        });
        iv.start = 0;
    }
    let mut setup_order: Vec<usize> = (0..groups.len())
        .filter(|&g| !pinned[g] && setup_intervals[g].is_some())
        .collect();
    setup_order.sort_by_key(|&g| setup_intervals[g].map(|iv| iv.start));
    let mut setup_busy = Vec::new();
    for g in setup_order {
        let Some(iv) = setup_intervals[g] else {
            continue;
        };
        let size = groups.size(g);
        let at = first_free_run(&setup_busy, size, iv.start);
        if setup_busy.len() < at + size {
            setup_busy.resize(at + size, 0);
        }
        for slot in &mut setup_busy[at..at + size] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = iv.end;
        }
        groups.assign(g, base + at, &mut map);
    }

    let mut order: Vec<usize> = (0..groups.len())
        .filter(|&g| !pinned[g] && intervals[g].is_some())
        .collect();
    order.sort_by_key(|&g| intervals[g].map(|iv| iv.start));
    let mut busy_until: Vec<usize> = Vec::new();
    for g in order {
        let Some(iv) = intervals[g] else { continue };
        let size = groups.size(g);
        let reused = match copies[g] {
            Some(src) => coalesced_at(&busy_until, &map, base, src, size, iv.start),
            None => None,
        };
        let at = match reused {
            Some(at) => at,
            None => match copies[g] {
                Some(src) if loop_share[g] => {
                    match map
                        .get(src as usize)
                        .copied()
                        .filter(|&slot| slot != u16::MAX && slot as usize >= base)
                    {
                        Some(slot) => slot as usize - base,
                        None => first_free_run(&busy_until, size, iv.start),
                    }
                }
                _ => first_free_run(&busy_until, size, iv.start),
            },
        };
        if busy_until.len() < at + size {
            busy_until.resize(at + size, 0);
        }
        for slot in &mut busy_until[at..at + size] {
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
            *slot = (*slot).max(iv.end);
        }
        groups.assign(g, base + at, &mut map);
    }

    let lookup = |r: u16| map.get(r as usize).copied().unwrap_or(r);
    for op in shader.setup_ops.iter_mut().chain(&mut shader.ops) {
        op.map_regs(lookup);
    }
    for (r, _) in &mut shader.const_inits {
        *r = lookup(*r);
    }
    for (r, _) in &mut shader.uniform_inits {
        *r = lookup(*r);
    }
    shader.num_regs = base + busy_until.len().max(setup_busy.len());
    shader.ops = drop_identity_moves(std::mem::take(&mut shader.ops));
}

/// For each unpinned copy group whose first live op is `Mov` (one register) or `VecMov` (2..=4
/// contiguous registers), the source base, when the source is another unpinned group of the same
/// size and a must-analysis proves the copy runs before every read of the destination.
pub(super) fn copy_sources(
    shader: &CompiledShader,
    groups: &Groups,
    pinned: &[bool],
    intervals: &[Option<Interval>],
) -> (Vec<Option<u16>>, Vec<bool>) {
    let mut copies = vec![None; groups.len()];
    let mut candidate: Vec<Option<u32>> = vec![None; shader.num_regs];
    let mut bit_of_group: Vec<Option<u32>> = vec![None; groups.len()];
    let mut sources: Vec<u16> = Vec::new();
    let mut op_bits: Vec<(u32, u32)> = Vec::new();
    for g in 0..groups.len() {
        let size = groups.size(g);
        if pinned.get(g).copied().unwrap_or(true) || !(1..=4).contains(&size) {
            continue;
        }
        let Some(iv) = intervals[g] else { continue };
        if !iv.written_first {
            continue;
        }
        let dst = groups.starts[g] as u16;
        let src = match shader.ops.get(iv.start).copied() {
            Some(Op::Mov { dst: d, src }) if size == 1 && d == dst && d != src => src,
            Some(Op::VecMov { count, dst: d, src }) if usize::from(count) == size && d == dst => {
                if d == src {
                    continue;
                }
                src
            }
            _ => continue,
        };
        let Some(&source_group) = groups.of.get(src as usize) else {
            continue;
        };
        if source_group == g
            || pinned.get(source_group).copied().unwrap_or(true)
            || groups.size(source_group) != size
            || groups.starts[source_group] != src as usize
        {
            continue;
        }
        let dst_range = dst as usize..dst as usize + size;
        if dst_range
            .clone()
            .any(|r| candidate.get(r).copied().flatten().is_some())
        {
            continue;
        }
        let bit = sources.len() as u32;
        op_bits.push((iv.start as u32, bit));
        for r in dst_range {
            if let Some(slot) = candidate.get_mut(r) {
                *slot = Some(bit);
            }
        }
        bit_of_group[g] = Some(bit);
        sources.push(src);
    }
    if sources.is_empty() {
        return (copies, vec![false; groups.len()]);
    }
    // Sharing a register is only safe when the copy runs before every read of `dst`; otherwise
    // the read would see the source where `dst` still holds its earlier value.
    op_bits.sort_unstable_by_key(|&(op, _)| op);
    let ins = must_reach(&shader.ops, &op_bits, sources.len() as u32);
    let mut dominated = vec![true; sources.len()];
    let mut reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        reads.clear();
        op.collect_reads(&mut reads);
        for &r in &reads {
            let Some(bit) = candidate.get(r as usize).copied().flatten() else {
                continue;
            };
            if !ins.bit_set(i, bit) {
                dominated[bit as usize] = false;
            }
        }
    }
    // A copy at a loop top of a value the loop never rewrites may share the invariant's register
    // even though the invariant stays live across the whole loop, because the copy is the
    // destination's only write and both then hold the same value.
    let writes = count_writes(&shader.ops, shader.num_regs);
    let in_loop = loop_body_ops(&shader.ops);
    let mut written_in_loop = vec![false; shader.num_regs];
    for (i, op) in shader.ops.iter().enumerate() {
        if in_loop.get(i).copied().unwrap_or(false) {
            mark_writes(op, &mut written_in_loop, true);
        }
    }
    let mut loop_share = vec![false; groups.len()];
    for (g, &bit) in bit_of_group.iter().enumerate() {
        if let Some(bit) = bit {
            if dominated[bit as usize] {
                let src = sources[bit as usize];
                copies[g] = Some(src);
                let size = groups.size(g);
                let dst = groups.starts[g];
                let copy_in_loop =
                    intervals[g].is_some_and(|iv| in_loop.get(iv.start).copied().unwrap_or(false));
                loop_share[g] = copy_in_loop
                    && (0..size).all(|k| writes.get(dst + k).copied().unwrap_or(0) == 1)
                    && (0..size).all(|k| {
                        !written_in_loop
                            .get(src as usize + k)
                            .copied()
                            .unwrap_or(true)
                    });
            }
        }
    }
    (copies, loop_share)
}

/// The allocator slots `src..src + size` already occupy, when they are the allocator's own
/// contiguous region and every slot's last use is at or before `start`, so the copy can write
/// them in place.
pub(super) fn coalesced_at(
    busy_until: &[usize],
    map: &[u16],
    base: usize,
    src: u16,
    size: usize,
    start: usize,
) -> Option<usize> {
    let slot = map.get(src as usize).copied()? as usize;
    if slot < base {
        return None;
    }
    let at = slot - base;
    let free = busy_until
        .get(at..at + size)?
        .iter()
        .all(|&end| end <= start);
    free.then_some(at)
}

/// Drops `Mov`/`VecMov` ops that allocation turned into identity writes, retargeting jumps.
pub(super) fn drop_identity_moves(ops: Vec<Op>) -> Vec<Op> {
    let keep: Vec<bool> = ops
        .iter()
        .map(|op| {
            !matches!(
                op,
                Op::Mov { dst, src } | Op::VecMov { dst, src, .. } if dst == src
            )
        })
        .collect();
    if keep.iter().all(|&k| k) {
        return ops;
    }
    retain_ops(ops, &keep)
}

/// Removes a `Mov`/`VecMov` copy by moving the producer onto the copy's destination. The
/// allocator can only coalesce a group whose first touch is the copy, so a value re-read from an
/// earlier live range never merges; here the producer simply writes the destination instead.
/// Reads of the destination before the copy keep their old value because only the copy moves.
#[inline(never)]
pub(super) fn coalesce_copy_chains(shader: &mut CompiledShader) -> bool {
    let n = shader.num_regs;
    if shader.ops.len() < 2 {
        return false;
    }
    if !shader
        .ops
        .iter()
        .any(|op| matches!(op, Op::Mov { .. } | Op::VecMov { .. }))
    {
        return false;
    }
    let blocks = block_ids(&shader.ops);
    let mut fixed = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if let Some(slot) = fixed.get_mut(r as usize) {
            *slot = true;
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if let Some(slot) = fixed.get_mut(r as usize) {
            *slot = true;
        }
    }
    let mut drop = vec![false; shader.ops.len()];
    let mut any = false;
    for i in 0..shader.ops.len() {
        let (count, dst, src) = match shader.ops[i] {
            Op::Mov { dst, src } => (1u16, dst, src),
            Op::VecMov { count, dst, src } => (u16::from(count), dst, src),
            _ => continue,
        };
        if count == 0 || dst == src || ranges_overlap(dst, src, count) {
            continue;
        }
        let block = blocks[i];
        let stop = i.saturating_sub(MAX_LOCAL_SCAN);
        // Every lane must be produced in this block by an op whose whole written run is part of
        // the copied range, so renaming it moves exactly the lanes the copy moved.
        let mut plan: Vec<(usize, u16, u16, u16)> = Vec::new();
        let mut lane = 0u16;
        let mut ok = true;
        while lane < count {
            let found = (stop..i).rev().find(|&p| {
                !drop[p] && blocks[p] == block && op_writes_reg(&shader.ops[p], src + lane)
            });
            let Some(p) = found else {
                ok = false;
                break;
            };
            let Some((base, width)) = tail_alu_dst(&mut shader.ops[p]) else {
                ok = false;
                break;
            };
            let (base, width) = (*base, width);
            if base != src + lane
                || width > count - lane
                || fixed.get((src + lane) as usize).copied().unwrap_or(true)
            {
                ok = false;
                break;
            }
            plan.push((p, base, dst + lane, width));
            lane += width;
        }
        if !ok || plan.is_empty() {
            continue;
        }
        let clear = plan.iter().all(|&(p, base, to, width)| {
            !(p + 1..i).any(|k| {
                !drop[k]
                    && (op_reads_range(&shader.ops[k], base, width)
                        || op_reads_range(&shader.ops[k], to, width)
                        || op_writes_range(&shader.ops[k], to, width))
            })
        });
        if !clear || !value_dead_after(&shader.ops, &blocks, src, count, i) {
            continue;
        }
        for &(p, _, to, width) in &plan {
            if let Some((slot, w)) = tail_alu_dst(&mut shader.ops[p]) {
                debug_assert_eq!(w, width);
                *slot = to;
            }
        }
        drop[i] = true;
        any = true;
    }
    if !any {
        return false;
    }
    let keep: Vec<bool> = drop.iter().map(|&d| !d).collect();
    shader.ops = retain_ops(std::mem::take(&mut shader.ops), &keep);
    true
}

/// Register slots the fixed fast path covers (`vm::FAST_REG_CAP`): 256 x 64 B = 16 KiB. Past it
/// the VM falls back to the wide interpreter, so the allocator's ceiling is a performance cliff.
pub(super) const FAST_REG_LIMIT: usize = 256;

/// Registers kept free below `FAST_REG_LIMIT`: the slow-path cliff is ~16% and one future pass
/// must not silently cross it, so rematerialization aims for `FAST_REG_LIMIT - FAST_REG_MARGIN`.
pub(super) const FAST_REG_MARGIN: usize = 4;

/// Unpins the cheapest body constants as `LoadConst` rematerializations until the register file
/// fits the fast path with margin: a pinned constant costs one register for the whole body, so a
/// shader near the cap can drop back under it by re-splatting its coldest constants.
#[inline(never)]
pub(super) fn rematerialize_overflow_constants(shader: &mut CompiledShader) {
    let target = FAST_REG_LIMIT - FAST_REG_MARGIN;
    // One round removes as many pins as the projected count needs; the second allocation can
    // still land high when the splats widen live ranges, so repeat until the target holds.
    for _ in 0..8 {
        if shader.num_regs <= target {
            return;
        }
        // Past the cap any candidate earns its splats; once the cap holds, only a single-block,
        // non-loop splat is cheap enough to spend on margin alone.
        let cheap_only = shader.num_regs <= FAST_REG_LIMIT;
        if !rematerialize_round(shader, target, cheap_only) {
            // No candidate left at this cost: at or below the cap still runs the fast path, so
            // accept the smaller margin instead of paying for more splats.
            return;
        }
    }
}

/// Marks the ops inside each backward-jump loop body, from its test through its back edge.
pub(super) fn loop_body_ops(ops: &[Op]) -> Vec<bool> {
    let mut inside = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let target = match *op {
            Op::LoopEnd { target } | Op::Jump { target } => target as usize,
            _ => continue,
        };
        if target > i {
            continue;
        }
        if let Some(range) = inside.get_mut(target..=i) {
            range.fill(true);
        }
    }
    inside
}

/// One rematerialization round: splats the cheapest body constants into their registers before
/// each straight-line block that reads them, then re-allocates. `cheap_only` restricts the
/// candidates to single-block, non-loop reads once the cap holds. Candidates rank by splats times
/// live span, loop membership, span, and uses, so a cold single-block constant wins.
#[inline(never)]
pub(super) fn rematerialize_round(
    shader: &mut CompiledShader,
    target: usize,
    cheap_only: bool,
) -> bool {
    let n = shader.num_regs;
    if shader.ops.is_empty() {
        return false;
    }
    let written = written_reg_flags(&shader.ops, n);
    let mut setup_reads = vec![false; n.max(max_reg(&shader.setup_ops))];
    for op in &shader.setup_ops {
        mark_reads(op, &mut setup_reads, true);
    }
    let reads = count_reads(&shader.ops, n);
    let blocks = block_ids(&shader.ops);
    let in_loop = loop_body_ops(&shader.ops);
    let mut first = vec![usize::MAX; n];
    let mut last = vec![0usize; n];
    let mut splats = vec![0u32; n];
    let mut last_block = vec![u32::MAX; n];
    let mut looped = vec![false; n];
    let mut op_reads = Vec::new();
    for (i, op) in shader.ops.iter().enumerate() {
        op_reads.clear();
        op.collect_reads(&mut op_reads);
        for &r in &op_reads {
            let slot = r as usize;
            if slot >= n {
                continue;
            }
            first[slot] = first[slot].min(i);
            last[slot] = i;
            if last_block[slot] != blocks[i] {
                splats[slot] += 1;
                last_block[slot] = blocks[i];
            }
            looped[slot] |= in_loop[i];
        }
    }
    let mut candidates: Vec<(u64, u8, u32, u32, u16, u32)> = Vec::new();
    for &(r, v) in &shader.const_inits {
        let slot = r as usize;
        if written.get(slot).copied().unwrap_or(true)
            || setup_reads.get(r as usize).copied().unwrap_or(false)
        {
            continue;
        }
        let uses = reads.get(slot).copied().unwrap_or(0);
        if uses > 0 {
            // A cheap candidate is read once in one straight-line block: one splat, one register.
            if cheap_only && (looped[slot] || splats[slot] > 1) {
                continue;
            }
            let span = last[slot].saturating_sub(first[slot]) as u32;
            let cost = u64::from(splats[slot]) * (u64::from(span) + 1);
            candidates.push((cost, u8::from(looped[slot]), span, uses, r, v.to_bits()));
        }
    }
    // Each unpinned constant frees at most one register, so a shader with too few candidates can
    // never reach the cap: leave it alone rather than paying for splats it cannot use.
    if n.saturating_sub(candidates.len()) > FAST_REG_LIMIT {
        return false;
    }
    // Cheapest first: one single-use constant in one block costs one `LoadConst` and frees a
    // register, while a constant spread across the body costs several splats and frees nothing.
    candidates.sort_unstable();
    let want = n.saturating_sub(target).max(1).min(candidates.len());
    let selected: Vec<(u16, u32)> = candidates
        .into_iter()
        .take(want)
        .map(|(_, _, _, _, r, bits)| (r, bits))
        .collect();
    if selected.is_empty() {
        return false;
    }

    let ops = std::mem::take(&mut shader.ops);
    let mut inserts: Vec<(usize, Op)> = Vec::new();
    for &(c, bits) in &selected {
        let idx = match shader.const_pool.iter().position(|&b| b == bits) {
            Some(p) => p,
            None => {
                shader.const_pool.push(bits);
                shader.const_pool.len() - 1
            }
        };
        // One splat per straight-line block is enough: only this pass writes the register now,
        // so the definition reaches every later use in its block.
        let mut defined: Option<u32> = None;
        for (i, op) in ops.iter().enumerate() {
            if !op.reads_reg(c) || defined == Some(blocks[i]) {
                continue;
            }
            inserts.push((
                i,
                Op::LoadConst {
                    dst: c,
                    idx: idx as u16,
                },
            ));
            defined = Some(blocks[i]);
        }
    }
    if inserts.is_empty() {
        shader.ops = ops;
        return false;
    }
    inserts.sort_by_key(|&(at, _)| at);
    let mut out = Vec::with_capacity(ops.len() + inserts.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut pending = inserts.into_iter().peekable();
    for (i, &op) in ops.iter().enumerate() {
        // A jump into a splat's use must land on the splat instead.
        remap[i] = out.len() as u32;
        while let Some(&(at, load)) = pending.peek() {
            if at != i {
                break;
            }
            out.push(load);
            pending.next();
        }
        out.push(op);
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    shader
        .const_inits
        .retain(|&(r, _)| !selected.iter().any(|&(c, _)| c == r));
    allocate_registers(shader);
    true
}
